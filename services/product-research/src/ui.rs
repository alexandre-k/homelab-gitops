//! Private web UI (`/`, `/ui/*`, `/ui/api/*`).
//!
//! Access policy (middleware `guard`):
//!   - requests that came through the Cloudflare tunnel (CF-* headers) or name a
//!     public hostname get 404 unless ENABLE_PUBLIC_UI=true
//!   - if UI_ADMIN_PASSWORD is set, HTTP Basic auth is required (always when public)
//!   - state-changing UI API calls need `X-Requested-With: pr-ui` (CSRF: a custom
//!     header forces a CORS preflight that this server never approves)

use crate::api::{EstimateQ, estimate_value};
use crate::app::{App, Job, ct_eq, is_public_request};
use crate::db::{Price, random_id};
use crate::research::{CompareRequest, ResearchRequest};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::UnboundedReceiverStream;

const INDEX: &str = include_str!("../static/index.html");
const BILLING: &str = include_str!("../static/billing.html");
const APP_JS: &str = include_str!("../static/app.js");
const BILLING_JS: &str = include_str!("../static/billing.js");
const STYLE: &str = include_str!("../static/style.css");

pub fn router(app: Arc<App>) -> Router<Arc<App>> {
    Router::new()
        .route("/", get(|| async { Redirect::to("/ui/") }))
        .route("/ui", get(|| async { Redirect::to("/ui/") }))
        .route("/ui/", get(|| async { page(INDEX) }))
        .route("/ui/billing", get(|| async { page(BILLING) }))
        .route(
            "/ui/static/app.js",
            get(|| async { asset(APP_JS, "text/javascript") }),
        )
        .route(
            "/ui/static/billing.js",
            get(|| async { asset(BILLING_JS, "text/javascript") }),
        )
        .route(
            "/ui/static/style.css",
            get(|| async { asset(STYLE, "text/css") }),
        )
        .route("/ui/api/models", get(models))
        .route("/ui/api/estimate", get(estimate))
        .route("/ui/api/jobs", post(start_job))
        .route("/ui/api/jobs/{id}/events", get(job_events))
        .route("/ui/api/reports", get(reports))
        .route("/ui/api/reports/{id}", get(report))
        .route("/ui/api/billing/overview", get(overview))
        .route("/ui/api/billing/keys", post(create_key))
        .route("/ui/api/billing/keys/{id}/revoke", post(revoke_key))
        .route("/ui/api/billing/keys/{id}/grant", post(grant))
        .route("/ui/api/billing/keys/{id}/topup", post(topup))
        .route(
            "/ui/api/billing/payments/{id}/refresh",
            post(refresh_payment),
        )
        .route("/ui/api/billing/pricing", put(set_price))
        .route("/ui/api/billing/l402/test", post(l402_test))
        .route("/ui/api/billing/l402/fake-pay", post(fake_pay))
        .route_layer(middleware::from_fn_with_state(app, guard))
}

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

fn page(html: &'static str) -> Response {
    (
        [
            (header::CONTENT_SECURITY_POLICY, CSP),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Html(html),
    )
        .into_response()
}
fn asset(body: &'static str, ct: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, ct),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}
fn bad(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({"error": msg.into()}))).into_response()
}

fn basic_ok(app: &App, h: &HeaderMap) -> bool {
    let Some(pw) = app.cfg.ui_admin_password.as_deref() else {
        return false;
    };
    let Some(b64) = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
    else {
        return false;
    };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
        return false;
    };
    let s = String::from_utf8_lossy(&raw);
    let (u, p) = s.split_once(':').unwrap_or(("", ""));
    // Evaluate both comparisons to keep timing independent of which one fails.
    ct_eq(u, &app.cfg.ui_admin_user) & ct_eq(p, pw)
}

pub async fn guard(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let public = is_public_request(&app.cfg.public_host_suffixes, h);
    if public && !app.cfg.enable_public_ui {
        app.metrics
            .ui_blocked_public
            .fetch_add(1, Ordering::Relaxed);
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let need_auth = app.cfg.ui_admin_password.is_some() || public;
    if need_auth && !basic_ok(&app, h) {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"product-research\", charset=\"UTF-8\"",
            )],
            "authentication required",
        )
            .into_response();
    }
    if req.method() != Method::GET
        && h.get("x-requested-with").and_then(|v| v.to_str().ok()) != Some("pr-ui")
    {
        return (StatusCode::FORBIDDEN, "missing X-Requested-With").into_response();
    }
    next.run(req).await
}

async fn models(State(app): State<Arc<App>>) -> Response {
    match app.engine.llm.models().await {
        Ok(m) => Json(json!({"default": app.engine.llm.default_model, "models": m, "search_backends": app.engine.search.configured()})).into_response(),
        Err(e) => Json(json!({"default": app.engine.llm.default_model, "models": [], "error": e, "search_backends": app.engine.search.configured()})).into_response(),
    }
}

async fn estimate(State(app): State<Arc<App>>, Query(q): Query<EstimateQ>) -> Response {
    match estimate_value(&app, &q).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
struct StartJob {
    kind: String,
    #[serde(flatten)]
    rest: Value,
}

async fn start_job(State(app): State<Arc<App>>, Json(b): Json<StartJob>) -> Response {
    enum J {
        R(ResearchRequest),
        C(CompareRequest),
    }
    let job = match b.kind.as_str() {
        "research" => match serde_json::from_value::<ResearchRequest>(b.rest)
            .map_err(|e| e.to_string())
            .and_then(|mut r| r.normalize().map(|_| r))
        {
            Ok(r) => J::R(r),
            Err(e) => return bad(StatusCode::BAD_REQUEST, e),
        },
        "compare" => match serde_json::from_value::<CompareRequest>(b.rest)
            .map_err(|e| e.to_string())
            .and_then(|mut c| c.normalize().map(|_| c))
        {
            Ok(c) => J::C(c),
            Err(e) => return bad(StatusCode::BAD_REQUEST, e),
        },
        _ => return bad(StatusCode::BAD_REQUEST, "kind must be research or compare"),
    };
    let id = random_id("job_");
    let (btx, _) = broadcast::channel::<Value>(64);
    {
        let mut jobs = app.jobs.lock().unwrap_or_else(|p| p.into_inner());
        let cutoff = crate::db::now() - 3600;
        jobs.retain(|_, j| j.created > cutoff);
        if jobs.len() >= 50 {
            return bad(StatusCode::TOO_MANY_REQUESTS, "too many jobs in flight");
        }
        jobs.insert(
            id.clone(),
            Job {
                created: crate::db::now(),
                events: vec![],
                done: false,
                tx: btx,
            },
        );
    }
    let (ptx, mut prx) = mpsc::unbounded_channel::<Value>();
    let app2 = app.clone();
    let jid = id.clone();
    // Fan pipeline events into the job buffer + live subscribers.
    let pump = tokio::spawn({
        let app = app.clone();
        let jid = jid.clone();
        async move {
            while let Some(ev) = prx.recv().await {
                push(&app, &jid, ev, false);
            }
        }
    });
    tokio::spawn(async move {
        let app = app2;
        let started = std::time::Instant::now();
        let (kind, res) = match job {
            J::R(r) => ("research", app.engine.research(r, Some(ptx)).await),
            J::C(c) => ("compare", app.engine.compare(c, Some(ptx)).await),
        };
        let _ = pump.await;
        let final_ev = match res {
            Ok(out) => {
                app.metrics.research_ok.fetch_add(1, Ordering::Relaxed);
                let rid = random_id("rep_");
                let q = out.report["meta"]["query"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                let _ = app
                    .db
                    .save_report(
                        rid.clone(),
                        kind.into(),
                        q,
                        out.model.clone(),
                        "ui".into(),
                        out.report.clone(),
                    )
                    .await;
                let _ = app
                    .db
                    .log_usage(crate::db::Usage {
                        payer: "ui".into(),
                        endpoint: kind.into(),
                        model: out.model.clone(),
                        prompt_tokens: out.tokens.prompt,
                        completion_tokens: out.tokens.completion,
                        credits: 0,
                        status: "ok".into(),
                        duration_ms: started.elapsed().as_millis() as i64,
                    })
                    .await;
                json!({"type": "result", "report_id": rid, "report": out.report, "markdown": out.markdown,
                       "tokens": {"prompt": out.tokens.prompt, "completion": out.tokens.completion}})
            }
            Err(e) => {
                app.metrics.research_failed.fetch_add(1, Ordering::Relaxed);
                json!({"type": "error", "message": e})
            }
        };
        push(&app, &jid, final_ev, true);
    });
    Json(json!({"job_id": id})).into_response()
}

fn push(app: &App, id: &str, ev: Value, done: bool) {
    let mut jobs = app.jobs.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(j) = jobs.get_mut(id) {
        // Keep progress small in memory; the final result is kept for late subscribers.
        if j.events.len() < 200 || done {
            j.events.push(ev.clone());
        }
        j.done |= done;
        let _ = j.tx.send(ev);
    }
}

async fn job_events(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let (buffered, mut rx, done) = {
        let jobs = app.jobs.lock().unwrap_or_else(|p| p.into_inner());
        let Some(j) = jobs.get(&id) else {
            return bad(StatusCode::NOT_FOUND, "no such job");
        };
        (j.events.clone(), j.tx.subscribe(), j.done)
    };
    let (tx, orx) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        let mut finished = done;
        for e in buffered {
            let _ = tx.send(e);
        }
        while !finished {
            match rx.recv().await {
                Ok(e) => {
                    finished = matches!(e["type"].as_str(), Some("result" | "error"));
                    if tx.send(e).is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
    let s = UnboundedReceiverStream::new(orx)
        .map(|v| Ok::<_, Infallible>(Event::default().data(v.to_string())));
    Sse::new(s).keep_alive(KeepAlive::default()).into_response()
}

async fn reports(State(app): State<Arc<App>>) -> Response {
    match app.db.list_reports(50).await {
        Ok(r) => Json(json!({"reports": r})).into_response(),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize, Default)]
struct Fmt {
    #[serde(default)]
    format: String,
}

async fn report(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Query(f): Query<Fmt>,
) -> Response {
    match app.db.get_report(id.clone()).await {
        Ok(Some(v)) => match f.format.as_str() {
            "md" | "markdown" => (
                [
                    (
                        header::CONTENT_TYPE,
                        "text/markdown; charset=utf-8".to_string(),
                    ),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{id}.md\""),
                    ),
                ],
                crate::research::to_markdown(&v),
            )
                .into_response(),
            "json" => (
                [
                    (header::CONTENT_TYPE, "application/json".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{id}.json\""),
                    ),
                ],
                serde_json::to_string_pretty(&v).unwrap_or_default(),
            )
                .into_response(),
            _ => Json(json!({"report": v, "markdown": crate::research::to_markdown(&v)}))
                .into_response(),
        },
        Ok(None) => bad(StatusCode::NOT_FOUND, "no such report"),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

// ── Billing admin ─────────────────────────────────────────────────────────────
async fn overview(State(app): State<Arc<App>>) -> Response {
    let (stats, keys, intents, pricing) = (
        app.db.stats().await,
        app.db.list_api_keys().await,
        app.db.list_intents(100).await,
        app.db.list_pricing().await,
    );
    match (stats, keys, intents, pricing) {
        (Ok(s), Ok(k), Ok(i), Ok(p)) => Json(json!({
            "stats": s, "keys": k, "payments": i, "pricing": p,
            "trial_balance": app.db.trial_balance().await.unwrap_or(i64::MIN),
            "config": {
                "billing_enabled": app.cfg.billing_enabled,
                "payment_backend": app.cfg.payment_backend,
                "l402": app.billing.l402_available(),
                "msat_per_credit": app.cfg.msat_per_credit,
                "stripe": app.billing.stripe.is_some(),
                "paypay": app.billing.paypay.is_some(),
                "internal_tokens": app.cfg.internal_tokens.len(),
                "public_ui": app.cfg.enable_public_ui,
            }
        }))
        .into_response(),
        _ => bad(StatusCode::INTERNAL_SERVER_ERROR, "database error"),
    }
}

#[derive(Deserialize)]
struct NewKey {
    #[serde(default)]
    label: String,
    #[serde(default)]
    grant: i64,
}

async fn create_key(State(app): State<Arc<App>>, Json(b): Json<NewKey>) -> Response {
    let label: String = b.label.chars().take(80).collect();
    match app.db.create_api_key(label).await {
        Ok((k, secret)) => {
            let bal = if b.grant > 0 {
                app.db
                    .grant(k.id.clone(), b.grant, "admin grant at creation".into())
                    .await
                    .unwrap_or(0)
            } else {
                0
            };
            Json(json!({"api_key": secret, "key": k, "balance": bal})).into_response()
        }
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn revoke_key(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.db.revoke_api_key(id).await {
        Ok(true) => Json(json!({"revoked": true})).into_response(),
        Ok(false) => bad(StatusCode::NOT_FOUND, "no such active key"),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct Amount {
    #[serde(default)]
    credits: i64,
    #[serde(default)]
    amount: i64,
    #[serde(default)]
    method: String,
}

async fn grant(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(b): Json<Amount>,
) -> Response {
    if b.credits <= 0 || b.credits > 10_000_000 {
        return bad(StatusCode::BAD_REQUEST, "credits must be 1..10000000");
    }
    if !app.db.key_exists(id.clone()).await.unwrap_or(false) {
        return bad(StatusCode::NOT_FOUND, "no such active key");
    }
    match app.db.grant(id, b.credits, "admin grant".into()).await {
        Ok(bal) => Json(json!({"balance": bal})).into_response(),
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn topup(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    Json(b): Json<Amount>,
) -> Response {
    let method = if b.method.is_empty() {
        "lightning"
    } else {
        &b.method
    };
    match app.billing.create_topup(&id, method, b.amount).await {
        Ok(p) => Json(json!(p)).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn refresh_payment(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.billing.refresh_intent(&id).await {
        Ok(p) => Json(json!(p)).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

async fn set_price(State(app): State<Arc<App>>, Json(p): Json<Price>) -> Response {
    if !["research", "compare", "models"].contains(&p.endpoint.as_str()) {
        return bad(
            StatusCode::BAD_REQUEST,
            "endpoint must be research | compare | models",
        );
    }
    match app.db.set_price(p).await {
        Ok(()) => {
            Json(json!({"ok": true, "pricing": app.db.list_pricing().await.unwrap_or_default()}))
                .into_response()
        }
        Err(e) => bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct L402Test {
    #[serde(default = "research")]
    endpoint: String,
    #[serde(default)]
    depth: String,
}
fn research() -> String {
    "research".into()
}

/// Mint a real L402 challenge exactly as an anonymous API caller would get it.
async fn l402_test(State(app): State<Arc<App>>, Json(b): Json<L402Test>) -> Response {
    let p = match app.db.price(b.endpoint.clone()).await {
        Ok(p) => p,
        Err(e) => return bad(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let credits = crate::billing::estimate_credits(
        &p,
        crate::billing::estimate_tokens(&b.endpoint, &b.depth, 2),
    )
    .max(1);
    match app.billing.l402_challenge(&b.endpoint, credits).await {
        Ok(c) => {
            let mac = c.macaroon.to_base64();
            Json(json!({
                "invoice": c.bolt11, "macaroon": mac, "credits": c.credits, "amount_sat": c.amount_sat, "payment_id": c.intent_id,
                "www_authenticate": crate::billing::l402::www_authenticate(&c.macaroon, &c.bolt11)[0],
                "fake_backend": app.billing.fake.is_some(),
                "curl": format!("curl -sS -X POST {}/api/v1/{} -H 'Content-Type: application/json' -H 'Authorization: L402 {}:<PREIMAGE_HEX>' -d '{{\"query\":\"...\"}}'",
                                app.cfg.public_base_url.trim_end_matches('/'), b.endpoint, mac),
            }))
            .into_response()
        }
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
struct FakePay {
    invoice: String,
}

async fn fake_pay(State(app): State<Arc<App>>, Json(b): Json<FakePay>) -> Response {
    let Some(f) = &app.billing.fake else {
        return bad(StatusCode::BAD_REQUEST, "only with PAYMENT_BACKEND=fake");
    };
    match f.pay(&b.invoice) {
        Ok(preimage) => Json(json!({"preimage": preimage})).into_response(),
        Err(e) => bad(StatusCode::BAD_REQUEST, e),
    }
}
