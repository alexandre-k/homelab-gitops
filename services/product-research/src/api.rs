//! Billable REST API (`/api/v1/*`) + payment webhooks. Public-safe: no UI here.

use crate::app::{App, bearer};
use crate::billing;
use crate::db::random_id;
use crate::research::{CompareRequest, ResearchRequest};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/api/v1", get(index))
        .route("/api/v1/models", get(models))
        .route("/api/v1/estimate", get(estimate))
        .route("/api/v1/research", post(research))
        .route("/api/v1/compare", post(compare))
        .route("/api/v1/reports/{id}", get(report))
        .route("/api/v1/account", get(account))
        .route("/api/v1/billing/keys", post(create_key))
        .route("/api/v1/billing/topup", post(topup))
        .route("/api/v1/billing/payments/{id}", get(payment))
        .route("/api/v1/billing/webhooks/{provider}", post(webhook))
}

fn err(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({"error": msg.into()}))).into_response()
}

async fn index(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({
        "service": "product-research",
        "version": env!("CARGO_PKG_VERSION"),
        "endpoints": {
            "POST /api/v1/research": "{query, category?, criteria?, model?, depth?: quick|standard|deep}",
            "POST /api/v1/compare": "{items: [..], criteria?, model?}",
            "GET /api/v1/models": "models configured in llama-swap",
            "GET /api/v1/estimate?endpoint=research&depth=standard": "credit + sat estimate",
            "POST /api/v1/billing/keys": "create a prepaid key (+ optional Lightning top-up)",
            "POST /api/v1/billing/topup": "{method: lightning|onchain|stripe|paypay, amount}",
            "POST /mcp": "Model Context Protocol (Streamable HTTP)",
        },
        "payment": {
            "l402": app.billing.l402_available(),
            "backend": app.cfg.payment_backend,
            "msat_per_credit": app.cfg.msat_per_credit,
            "stripe": app.billing.stripe.is_some(),
            "paypay": app.billing.paypay.is_some(),
        }
    }))
}

async fn models(State(app): State<Arc<App>>) -> Response {
    match app.engine.llm.models().await {
        Ok(m) => {
            Json(json!({"default": app.engine.llm.default_model, "models": m})).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct EstimateQ {
    #[serde(default = "research_ep")]
    pub endpoint: String,
    #[serde(default)]
    pub depth: String,
    #[serde(default)]
    pub items: usize,
}
fn research_ep() -> String {
    "research".into()
}

pub async fn estimate_value(app: &App, q: &EstimateQ) -> Result<Value, String> {
    let p = app
        .db
        .price(q.endpoint.clone())
        .await
        .map_err(|e| e.to_string())?;
    let credits =
        billing::estimate_credits(&p, billing::estimate_tokens(&q.endpoint, &q.depth, q.items));
    let msat = (credits.max(0) as u64) * app.cfg.msat_per_credit;
    Ok(
        json!({"endpoint": q.endpoint, "credits_max": credits, "sat_max": msat.div_ceil(1000), "price": p,
              "note": "API keys are charged actual usage (base + per 1k tokens), at most credits_max; L402 pays credits_max per call."}),
    )
}

async fn estimate(State(app): State<Arc<App>>, Query(q): Query<EstimateQ>) -> Response {
    match estimate_value(&app, &q).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize, Default)]
struct Fmt {
    #[serde(default)]
    format: String,
}

async fn research(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(f): Query<Fmt>,
    body: Bytes,
) -> Response {
    let mut req: ResearchRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
    };
    if let Err(e) = req.normalize() {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let charge = match app.authorize(&headers, "research", &req.depth, 0).await {
        Ok(c) => c,
        Err(d) => return d.into_response_with(None),
    };
    let query = req.query.clone();
    let result = app.engine.research(req, None).await;
    finish(&app, charge, "research", &query, result, &f.format).await
}

async fn compare(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(f): Query<Fmt>,
    body: Bytes,
) -> Response {
    let mut req: CompareRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
    };
    if let Err(e) = req.normalize() {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let charge = match app
        .authorize(&headers, "compare", "", req.items.len())
        .await
    {
        Ok(c) => c,
        Err(d) => return d.into_response_with(None),
    };
    let query = req.items.join(" vs ");
    let result = app.engine.compare(req, None).await;
    finish(&app, charge, "compare", &query, result, &f.format).await
}

async fn finish(
    app: &App,
    charge: crate::app::Charge,
    kind: &str,
    query: &str,
    result: Result<crate::research::Outcome, String>,
    format: &str,
) -> Response {
    match result {
        Ok(out) => {
            app.metrics.research_ok.fetch_add(1, Ordering::Relaxed);
            let (charged, remaining) = app.settle(&charge, &out.model, out.tokens, true).await;
            let id = random_id("rep_");
            let _ = app
                .db
                .save_report(
                    id.clone(),
                    kind.into(),
                    query.into(),
                    out.model.clone(),
                    charge.payer.label(),
                    out.report.clone(),
                )
                .await;
            let mut r = if format == "markdown" {
                (
                    [("content-type", "text/markdown; charset=utf-8")],
                    out.markdown,
                )
                    .into_response()
            } else {
                Json(json!({"id": id, "report": out.report, "markdown": out.markdown, "credits_charged": charged, "credits_remaining": remaining}))
                    .into_response()
            };
            App::billing_headers(&mut r, &charge, charged, remaining);
            r
        }
        Err(e) => {
            app.metrics.research_failed.fetch_add(1, Ordering::Relaxed);
            let (charged, remaining) = app.settle(&charge, "", Default::default(), false).await;
            let mut r = err(StatusCode::BAD_GATEWAY, format!("{e} (not charged)"));
            App::billing_headers(&mut r, &charge, charged, remaining);
            r
        }
    }
}

async fn report(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Query(f): Query<Fmt>,
) -> Response {
    match app.db.get_report(id).await {
        Ok(Some(v)) if f.format == "markdown" => (
            [("content-type", "text/markdown; charset=utf-8")],
            crate::research::to_markdown(&v),
        )
            .into_response(),
        Ok(Some(v)) => Json(v).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, "no such report"),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn key_from(app: &App, h: &HeaderMap) -> Result<crate::db::ApiKey, Response> {
    let tok = bearer(h)
        .filter(|t| t.starts_with("pr_live_"))
        .ok_or_else(|| {
            err(
                StatusCode::UNAUTHORIZED,
                "Authorization: Bearer pr_live_... required",
            )
        })?;
    app.db
        .find_api_key(tok.into())
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "unknown or revoked API key"))
}

async fn account(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let k = match key_from(&app, &headers).await {
        Ok(k) => k,
        Err(r) => return r,
    };
    let bal = app.db.balance(k.id.clone()).await.unwrap_or(0);
    Json(json!({"key": k, "balance": bal})).into_response()
}

#[derive(Deserialize)]
struct CreateKey {
    #[serde(default)]
    label: String,
    #[serde(default)]
    topup_credits: i64,
    #[serde(default = "ln")]
    method: String,
}
fn ln() -> String {
    "lightning".into()
}

/// Zero-signup prepaid key: rate-limited, starts at 0 credits, optional top-up invoice.
async fn create_key(State(app): State<Arc<App>>, Json(b): Json<CreateKey>) -> Response {
    {
        let mut bucket = app.key_bucket.lock().unwrap_or_else(|p| p.into_inner());
        let now = crate::db::now();
        if now - bucket.0 > 3600 {
            *bucket = (now, 0);
        }
        if bucket.1 >= 30 {
            return err(
                StatusCode::TOO_MANY_REQUESTS,
                "key creation rate limit; try again later",
            );
        }
        bucket.1 += 1;
    }
    let label: String = b.label.chars().take(60).collect();
    let (key, secret) = match app
        .db
        .create_api_key(format!("self-service {label}").trim().to_string())
        .await
    {
        Ok(k) => k,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let topup = if b.topup_credits > 0 {
        match app
            .billing
            .create_topup(&key.id, &b.method, b.topup_credits)
            .await
        {
            Ok(p) => json!(p),
            Err(e) => json!({"error": e}),
        }
    } else {
        Value::Null
    };
    (
        StatusCode::CREATED,
        Json(json!({"api_key": secret, "key": key, "topup": topup,
        "note": "Store the key now: only its hash is kept."})),
    )
        .into_response()
}

#[derive(Deserialize)]
struct Topup {
    method: String,
    amount: i64,
}

async fn topup(State(app): State<Arc<App>>, headers: HeaderMap, Json(b): Json<Topup>) -> Response {
    let k = match key_from(&app, &headers).await {
        Ok(k) => k,
        Err(r) => return r,
    };
    match app.billing.create_topup(&k.id, &b.method, b.amount).await {
        Ok(p) => (StatusCode::CREATED, Json(json!(p))).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn payment(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.billing.refresh_intent(&id).await {
        Ok(p) => Json(json!({"id": p.id, "status": p.status, "provider": p.provider, "credits_granted": p.credits_granted,
                             "amount_minor": p.amount_minor, "currency": p.currency, "payment_request": p.payment_request,
                             "address": p.address, "checkout_url": p.checkout_url}))
        .into_response(),
        Err(e) => err(StatusCode::NOT_FOUND, e),
    }
}

async fn webhook(
    State(app): State<Arc<App>>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if body.len() > 256 * 1024 {
        return err(StatusCode::PAYLOAD_TOO_LARGE, "too large");
    }
    match app.billing.handle_webhook(&provider, &headers, &body).await {
        Ok(s) => Json(json!({"status": s})).into_response(),
        // 4xx for bad signatures (do not retry), 5xx otherwise (provider retries).
        Err(e)
            if e.contains("signature")
                || e.contains("Sig")
                || e.contains("disabled")
                || e.contains("not set") =>
        {
            err(StatusCode::BAD_REQUEST, e)
        }
        Err(e) => {
            eprintln!("webhook {provider}: {e}");
            err(StatusCode::INTERNAL_SERVER_ERROR, "processing failed")
        }
    }
}
