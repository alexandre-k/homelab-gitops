//! HTTP surfaces.
//!
//! Public port (portal + account API, behind Traefik / the tunnel):
//!   GET  /, /topup                  PacketWraith Account (static, strict CSP, no third-party assets)
//!   GET  /api/v1/config             top-up presets, payments, registered apps, services catalog
//!   POST /api/v1/accounts           new account number (rate-limited), signs you in
//!   POST /api/v1/login              {account_number} -> session cookie
//!   POST /api/v1/logout
//!   GET  /api/v1/me                 balance, API keys (with how each was made), recent top-ups
//!   GET  /api/v1/usage?days=30      hourly spending per service and key (net of holds)
//!   DELETE /api/v1/me               delete the account (remaining credit is forfeited)
//!   POST /api/v1/keys               {label, services[], limit_micros?} -> API key (shown once)
//!   PATCH  /api/v1/keys/{id}        {label?, limit_micros?, expires_on?} (null clears)
//!   DELETE /api/v1/keys/{id}
//!   POST /api/v1/topups             {amount_cents} -> hosted checkout URL
//!   GET  /api/v1/topups/{id}        status (refreshes from the provider while pending)
//!   POST /api/v1/topups/{id}/simulate   PAYMENT_BACKEND=fake only
//!   POST /api/v1/webhooks/btcpay
//!
//! Account API auth: the session cookie, or `Authorization: Bearer <account number>`
//! (for apps such as a VPN client). API keys cannot manage the account.
//!
//! Internal port (service-to-service, `Authorization: Bearer <SERVICE_TOKEN_x>`):
//!   POST /v1/verify                 {credential} -> balance + per-service subject (no charge)
//!   POST /v1/authorize              {credential, amount_micros} -> hold
//!   POST /v1/holds/{id}/capture     {amount_micros} (capped at the hold)
//!   POST /v1/holds/{id}/release
//!   POST /v1/charge                 {credential, amount_micros} one-shot purchase
//!
//! `subject` (verify, charge) is a stable pseudonym of the account for the calling
//! service only: HMAC(pepper, service, account). A service can recognise the same
//! member across visits and keys (comments, subscriptions) without ever learning
//! the account number, and two services cannot link their subjects.

use crate::config::Config;
use crate::db::{Db, Error, MICROS_PER_CENT};
use crate::ids::{self, Credential};
use crate::pay::{PayStatus, Provider};
use crate::ratelimit::Limiter;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{AppendHeaders, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub struct App {
    pub cfg: Config,
    pub db: Db,
    pub provider: Option<Provider>,
    signup: Limiter,
    login: Limiter,
    topups: Limiter,
    pub metrics: Metrics,
}

#[derive(Default)]
pub struct Metrics {
    pub accounts_created: AtomicU64,
    pub logins_failed: AtomicU64,
    pub authorize_ok: AtomicU64,
    pub authorize_denied: AtomicU64,
    pub captured_micros: AtomicU64,
    pub topups_settled: AtomicU64,
    pub topups_by_app: Mutex<HashMap<String, u64>>,
}

impl App {
    pub fn new(cfg: Config, db: Db, provider: Option<Provider>) -> Self {
        App {
            signup: Limiter::new(
                Duration::from_secs(3600),
                cfg.accounts_per_ip_per_hour,
                cfg.accounts_global_per_hour,
            ),
            login: Limiter::new(Duration::from_secs(600), 20, 600),
            topups: Limiter::new(Duration::from_secs(3600), 30, 2000),
            cfg,
            db,
            provider,
            metrics: Metrics::default(),
        }
    }
}

type St = State<Arc<App>>;

// ── errors ──────────────────────────────────────────────────────────────────────

pub struct ApiError(StatusCode, Value);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

fn err(status: StatusCode, msg: &str) -> ApiError {
    ApiError(status, json!({"error": msg}))
}

impl ApiError {
    fn from_db(e: Error, topup_url: &str) -> Self {
        match e {
            Error::Unauthorized => err(StatusCode::UNAUTHORIZED, "unknown account number or key"),
            Error::Forbidden => err(
                StatusCode::FORBIDDEN,
                "this key is not allowed for this service",
            ),
            Error::NotFound => err(StatusCode::NOT_FOUND, "not found"),
            Error::InsufficientFunds { balance } => ApiError(
                StatusCode::PAYMENT_REQUIRED,
                json!({"error": "not enough credit", "balance_micros": balance, "topup_url": topup_url}),
            ),
            Error::KeyLimit { limit, spent } => ApiError(
                StatusCode::PAYMENT_REQUIRED,
                json!({
                    "error": "this key reached the spending limit set for it",
                    "reason": "key_limit",
                    "limit_micros": limit,
                    "spent_micros": spent,
                    "topup_url": topup_url,
                }),
            ),
            Error::BadRequest(m) => err(StatusCode::BAD_REQUEST, &m),
            Error::Db(m) => {
                eprintln!("db error: {m}");
                err(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable")
            }
        }
    }
}

type R<T> = Result<T, ApiError>;

fn dbe(app: &App) -> impl Fn(Error) -> ApiError + '_ {
    move |e| ApiError::from_db(e, &app.cfg.public_url)
}

// ── helpers ─────────────────────────────────────────────────────────────────────

fn bearer(h: &HeaderMap) -> Option<&str> {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
}

/// Client address for rate limiting only (memory, one window). Behind cloudflared
/// and Traefik the socket peer is a proxy, so prefer the forwarded headers.
fn client_key(h: &HeaderMap, peer: SocketAddr) -> String {
    let hv = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).map(str::trim);
    hv("cf-connecting-ip")
        .or_else(|| hv("x-real-ip"))
        .or_else(|| {
            hv("x-forwarded-for")
                .and_then(|v| v.split(',').next())
                .map(str::trim)
        })
        .map(str::to_string)
        .unwrap_or_else(|| peer.ip().to_string())
}

pub fn now() -> i64 {
    crate::now()
}

const COOKIE: &str = "bs";

fn sign_session(key: &[u8], account_id: &str, exp: i64) -> String {
    let payload = format!("{account_id}.{exp}");
    let sig = ids::hmac_hex(key, &[b"session:", payload.as_bytes()]);
    format!("{payload}.{sig}")
}

pub fn verify_session(key: &[u8], token: &str, now: i64) -> Option<String> {
    let (payload, sig) = token.rsplit_once('.')?;
    let (account, exp) = payload.split_once('.')?;
    let exp: i64 = exp.parse().ok()?;
    let want = ids::hmac_hex(key, &[b"session:", payload.as_bytes()]);
    (exp > now && ids::ct_eq(want.as_bytes(), sig.as_bytes())).then(|| account.to_string())
}

fn cookie_value(h: &HeaderMap, name: &str) -> Option<String> {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// Mark the cookie Secure when the browser reached us over HTTPS (Cloudflare sets
/// CF-Visitor, other proxies X-Forwarded-Proto). Plain-HTTP LAN access still works.
fn via_https(h: &HeaderMap) -> bool {
    let hv = |k: &str| h.get(k).and_then(|v| v.to_str().ok()).unwrap_or("");
    hv("cf-visitor").contains("https") || hv("x-forwarded-proto").eq_ignore_ascii_case("https")
}

fn session_cookie(app: &App, h: &HeaderMap, account_id: &str) -> HeaderValue {
    let ttl = app.cfg.session_ttl_secs;
    let secure = if app.cfg.insecure_cookies || !via_https(h) {
        ""
    } else {
        "; Secure"
    };
    HeaderValue::from_str(&format!(
        "{COOKIE}={}; Path=/; Max-Age={ttl}; HttpOnly; SameSite=Strict{secure}",
        sign_session(&app.cfg.session_key, account_id, now() + ttl)
    ))
    .expect("cookie header")
}

fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("bs=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict")
}

/// How the browser signed in, shown on the Connect screen ("Signed in with GitHub").
/// Display only: it grants nothing, so it is a plain cookie next to the session.
const PROVIDER_COOKIE: &str = "bp";
const SIGN_IN_METHODS: [&str; 3] = ["github", "google", "number"];

fn provider_cookie(app: &App, h: &HeaderMap, method: &str) -> HeaderValue {
    let method = if SIGN_IN_METHODS.contains(&method) { method } else { "oauth" };
    let secure = if app.cfg.insecure_cookies || !via_https(h) {
        ""
    } else {
        "; Secure"
    };
    HeaderValue::from_str(&format!(
        "{PROVIDER_COOKIE}={method}; Path=/; Max-Age={}; HttpOnly; SameSite=Strict{secure}",
        app.cfg.session_ttl_secs
    ))
    .expect("cookie header")
}

fn clear_provider_cookie() -> HeaderValue {
    HeaderValue::from_static("bp=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict")
}

fn signed_in_with(h: &HeaderMap) -> Option<String> {
    cookie_value(h, PROVIDER_COOKIE).filter(|m| SIGN_IN_METHODS.contains(&m.as_str()) || m == "oauth")
}

/// A spending limit for a new key: absent = no limit, otherwise 0 (free models only)
/// up to the largest single top-up.
fn check_limit(app: &App, limit: Option<i64>) -> R<Option<i64>> {
    match limit {
        Some(l) if l < 0 || l > app.cfg.topup_max_cents * MICROS_PER_CENT => Err(err(
            StatusCode::BAD_REQUEST,
            "limit_micros must be between 0 and the largest top-up",
        )),
        other => Ok(other),
    }
}

/// Browser calls must carry this header: a cross-site form cannot set it (CSRF).
fn require_xrw(h: &HeaderMap) -> R<()> {
    match h.get("x-requested-with").and_then(|v| v.to_str().ok()) {
        Some("billing") => Ok(()),
        _ => Err(err(
            StatusCode::FORBIDDEN,
            "missing X-Requested-With: billing",
        )),
    }
}

/// The signed-in account: session cookie (browser) or `Bearer <account number>` (apps).
async fn account(app: &App, h: &HeaderMap, mutating: bool) -> R<String> {
    if let Some(b) = bearer(h) {
        return match ids::parse_credential(b) {
            Some(Credential::Account(d)) => app.db.account_by_number(&d).await.map_err(dbe(app)),
            Some(Credential::ApiKey(_)) => Err(err(
                StatusCode::FORBIDDEN,
                "API keys cannot manage the account; use the account number",
            )),
            None => Err(err(
                StatusCode::UNAUTHORIZED,
                "unknown account number or key",
            )),
        };
    }
    let token = cookie_value(h, COOKIE).ok_or(err(StatusCode::UNAUTHORIZED, "not signed in"))?;
    let id = verify_session(&app.cfg.session_key, &token, now())
        .ok_or(err(StatusCode::UNAUTHORIZED, "session expired"))?;
    if mutating {
        require_xrw(h)?;
    }
    if !app.db.account_exists(&id).await.map_err(dbe(app))? {
        return Err(err(StatusCode::UNAUTHORIZED, "account no longer exists"));
    }
    Ok(id)
}

// ── routers ─────────────────────────────────────────────────────────────────────

pub fn public_router(app: Arc<App>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/topup", get(page))
        .route(
            "/app.js",
            get(|| static_file("text/javascript; charset=utf-8", APP_JS)),
        )
        .route(
            "/app.css",
            get(|| static_file("text/css; charset=utf-8", APP_CSS)),
        )
        .route("/icons/{name}", get(icon_asset))
        .route("/healthz", get(|| async { "ok" }))
        // Kubelet probes land here: the internal port requires a client certificate.
        .route("/readyz", get(readyz_public))
        .route("/api/v1/config", get(public_config))
        .route("/api/v1/apps", get(list_apps))
        .route("/api/v1/connect", get(check_connect).post(complete_connect))
        .route("/api/v1/topup-context", get(topup_context))
        .route("/api/v1/accounts", post(create_account))
        .route("/api/v1/login", post(login))
        .route("/api/v1/login/oauth", get(oauth_login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/me", get(me).delete(delete_me))
        .route("/api/v1/keys", post(create_key))
        .route("/api/v1/keys/{id}", delete(delete_key).patch(update_key))
        .route("/api/v1/usage", get(usage))
        .route("/api/v1/topups", post(create_topup))
        .route("/api/v1/topups/{id}", get(get_topup))
        .route("/api/v1/topups/{id}/simulate", post(simulate_topup))
        .route("/api/v1/webhooks/btcpay", post(btcpay_webhook))
        .fallback(|| async { err(StatusCode::NOT_FOUND, "not found") })
        .layer(axum::middleware::map_response_with_state(
            app.clone(),
            security_headers,
        ))
        .with_state(app)
}

pub fn internal_router(app: Arc<App>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .route("/v1/verify", post(verify))
        .route("/v1/authorize", post(authorize))
        .route("/v1/holds/{id}/capture", post(capture))
        .route("/v1/holds/{id}/release", post(release))
        .route("/v1/charge", post(charge))
        .fallback(|| async { err(StatusCode::NOT_FOUND, "not found") })
        .with_state(app)
}

fn origin_of(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let host_end = rest.find('/').unwrap_or(rest.len());
    let host = &rest[..host_end];
    if host.is_empty() || !matches!(scheme, "https" | "http") {
        return None;
    }
    Some(&url[..scheme.len() + 3 + host_end])
}

async fn security_headers(State(app): State<Arc<App>>, mut r: Response) -> Response {
    let h = r.headers_mut();
    let connect_src = match origin_of(&app.cfg.llm_api_url) {
        Some(origin) => format!("'self' {origin}"),
        None => "'self'".to_string(),
    };
    let csp = format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src {connect_src}; \
         form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
    );
    if let Ok(val) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, val);
    }
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

const INDEX_HTML: &str = include_str!("../static/index.html");
const APP_JS: &str = include_str!("../static/app.js");
const APP_CSS: &str = include_str!("../static/app.css");
const ICON_TRAILGRAPH: &str = include_str!("../static/icons/trailgraph.svg");
const ICON_PRODUCT_RESEARCH: &str = include_str!("../static/icons/product-research.svg");
const ICON_NEWS: &str = include_str!("../static/icons/news.svg");
const ICON_PORTFOLIO: &str = include_str!("../static/icons/portfolio.svg");

async fn index() -> Response {
    static_file("text/html; charset=utf-8", INDEX_HTML).await
}

/// The account page. On a legacy host (LEGACY_HOSTS) a plain page load moves to
/// PUBLIC_URL with the same path and query. A Connect popup (`?connect=`) stays put:
/// the opener checks the origin its key message comes from, so a site still set to the
/// old address must get it from there.
async fn page(State(app): St, uri: axum::http::Uri, h: HeaderMap) -> Response {
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(':').next().unwrap_or("").to_ascii_lowercase())
        .unwrap_or_default();
    let is_connect = uri
        .query()
        .is_some_and(|q| q.split('&').any(|kv| kv.starts_with("connect=")));
    if !is_connect && !host.is_empty() && app.cfg.legacy_hosts.contains(&host) {
        let target = format!(
            "{}{}",
            app.cfg.public_url,
            uri.path_and_query().map(|p| p.as_str()).unwrap_or("/")
        );
        if let Ok(v) = HeaderValue::from_str(&target) {
            return (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, v)]).into_response();
        }
    }
    index().await
}
async fn static_file(ct: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, ct)], body).into_response()
}
async fn icon_asset(Path(name): Path<String>) -> Response {
    let body = match name.as_str() {
        "trailgraph.svg" => ICON_TRAILGRAPH,
        "product-research.svg" => ICON_PRODUCT_RESEARCH,
        "news.svg" => ICON_NEWS,
        "portfolio.svg" => ICON_PORTFOLIO,
        _ => return err(StatusCode::NOT_FOUND, "not found").into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "cross-origin",
            ),
        ],
        body,
    )
        .into_response()
}

// ── public handlers ─────────────────────────────────────────────────────────────

async fn public_config(State(app): St) -> Json<Value> {
    Json(json!({
        "payments": app.provider.as_ref().map(|p| p.name()),
        "presets_cents": app.cfg.topup_presets,
        "min_cents": app.cfg.topup_min_cents,
        "max_cents": app.cfg.topup_max_cents,
        "currency": "USD",
        "oauth": app.cfg.oauth_enabled,
        "apps": app.cfg.apps.public_list(),
        "services_catalog": app.cfg.services,
        "llm_api_url": app.cfg.llm_api_url,
    }))
}

async fn list_apps(State(app): St) -> Response {
    (
        [
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (
                header::HeaderName::from_static("cross-origin-resource-policy"),
                "cross-origin",
            ),
        ],
        Json(app.cfg.apps.public_list()),
    )
        .into_response()
}

#[derive(Deserialize)]
struct ConnectQuery {
    connect: Option<String>,
    origin: Option<String>,
    services: Option<String>,
    /// Where to send the browser back with the key when the site did not open a
    /// popup (redirect mode). Must match the app's return prefixes and the origin.
    #[serde(rename = "return")]
    return_url: Option<String>,
}

/// A return URL for redirect-mode Connect: one of the app's return prefixes, on the
/// same origin the key is handed to.
fn connect_return(app: &App, app_id: &str, target_origin: &str, raw: Option<&str>) -> Option<String> {
    let url = app.cfg.apps.validate_return_url(app_id, raw?)?;
    let origin = reqwest::Url::parse(&url).ok()?.origin().ascii_serialization();
    (origin == target_origin).then_some(url)
}

async fn check_connect(
    State(app): St,
    Query(q): Query<ConnectQuery>,
    h: HeaderMap,
) -> Json<Value> {
    let Some(id) = q.connect.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return Json(json!({
            "valid": false,
            "apps": app.cfg.apps.public_list(),
        }));
    };
    let req_services: Vec<String> = q
        .services
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    match app
        .cfg
        .apps
        .resolve_connect(id, q.origin.as_deref(), &req_services, via_https(&h))
    {
        Ok(res) => Json(json!({
            "valid": true,
            "return_url": connect_return(&app, &res.app.id, &res.target_origin, q.return_url.as_deref()),
            "app": res.app,
            "target_origin": res.target_origin,
            "scopes": res.scopes,
        })),
        Err(_) => Json(json!({
            "valid": false,
            "apps": app.cfg.apps.public_list(),
        })),
    }
}

#[derive(Deserialize)]
struct CompleteConnect {
    app: String,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    services: Vec<String>,
    /// Total the new key may spend; absent = no limit, 0 = free models only.
    #[serde(default)]
    limit_micros: Option<i64>,
    #[serde(default)]
    return_url: Option<String>,
}

async fn complete_connect(
    State(app): St,
    h: HeaderMap,
    Json(b): Json<CompleteConnect>,
) -> R<Json<Value>> {
    let id = account(&app, &h, true).await?;
    let res = app
        .cfg
        .apps
        .resolve_connect(&b.app, b.origin.as_deref(), &b.services, via_https(&h))
        .map_err(|msg| {
            let status = if msg == "unregistered origin" {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            err(status, msg)
        })?;
    for s in &res.scopes {
        if !app.cfg.service_tokens.is_empty() && !app.cfg.service_tokens.contains_key(s) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                &format!("unknown service {s}"),
            ));
        }
    }
    let limit = check_limit(&app, b.limit_micros)?;
    let e = dbe(&app);
    let (kid, key, replaced) = app
        .db
        .connect_app_key(&id, &res.app.id, &res.target_origin, &res.scopes, limit)
        .await
        .map_err(&e)?;
    let balance = app.db.balance(&id).await.map_err(&e)?;
    let return_url = connect_return(&app, &res.app.id, &res.target_origin, b.return_url.as_deref());
    Ok(Json(json!({
        "return_url": return_url,
        "id": kid,
        "api_key": key,
        "app": res.app.id,
        "label": res.app.id,
        "services": res.scopes,
        "target_origin": res.target_origin,
        "balance_micros": balance,
        "limit_micros": limit,
        "replaced": replaced,
    })))
}

async fn create_account(
    State(app): St,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> R<Response> {
    require_xrw(&h)?;
    if !app.signup.allow(&client_key(&h, peer)) {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "too many new accounts, try again later",
        ));
    }
    let (id, number) = app.db.create_account().await.map_err(dbe(&app))?;
    app.metrics.accounts_created.fetch_add(1, Ordering::Relaxed);
    Ok((
        StatusCode::CREATED,
        AppendHeaders([
            (header::SET_COOKIE, session_cookie(&app, &h, &id)),
            (header::SET_COOKIE, provider_cookie(&app, &h, "number")),
        ]),
        Json(json!({"account_number": ids::format_account_number(&number)})),
    )
        .into_response())
}

#[derive(Deserialize)]
struct Login {
    account_number: String,
}

async fn login(
    State(app): St,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<Login>,
) -> R<Response> {
    require_xrw(&h)?;
    if !app.login.allow(&client_key(&h, peer)) {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "too many attempts, wait a few minutes",
        ));
    }
    let digits = ids::normalize_account_number(&b.account_number).ok_or(err(
        StatusCode::BAD_REQUEST,
        "an account number has 16 digits",
    ))?;
    match app.db.account_by_number(&digits).await {
        Ok(id) => Ok((
            AppendHeaders([
                (header::SET_COOKIE, session_cookie(&app, &h, &id)),
                (header::SET_COOKIE, provider_cookie(&app, &h, "number")),
            ]),
            Json(json!({"ok": true})),
        )
            .into_response()),
        Err(e) => {
            app.metrics.logins_failed.fetch_add(1, Ordering::Relaxed);
            Err(ApiError::from_db(e, &app.cfg.public_url))
        }
    }
}

async fn logout() -> Response {
    (
        AppendHeaders([
            (header::SET_COOKIE, clear_cookie()),
            (header::SET_COOKIE, clear_provider_cookie()),
        ]),
        Json(json!({"ok": true})),
    )
        .into_response()
}

#[derive(Deserialize)]
struct OAuthQuery {
    next: Option<String>,
    /// Which button the visitor pressed (github / google), for display only.
    provider: Option<String>,
}

fn sanitize_next(next: Option<&str>) -> &str {
    match next {
        Some(p) if p.starts_with('/') && !p.starts_with("//") && !p.contains('\r') && !p.contains('\n') => p,
        _ => "/",
    }
}

async fn oauth_login(
    State(app): St,
    Query(q): Query<OAuthQuery>,
    h: HeaderMap,
) -> R<Response> {
    if !app.cfg.oauth_enabled {
        return Err(err(StatusCode::NOT_FOUND, "not found"));
    }
    let target = sanitize_next(q.next.as_deref());
    let Some(subject) = h
        .get(app.cfg.oauth_user_header.as_str())
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        // Back on the page the visitor came from, which then says the sign-in did
        // not finish (a plain JSON error when there is no page to go back to).
        if q.next.is_none() {
            return Err(err(StatusCode::UNAUTHORIZED, "missing oauth identity header"));
        }
        // Before any #fragment, so the page sees it in its query string.
        let (path, frag) = target.split_once('#').map_or((target, ""), |(p, f)| (p, f));
        let sep = if path.contains('?') { '&' } else { '?' };
        let hash = if frag.is_empty() { String::new() } else { format!("#{frag}") };
        let back = format!("{path}{sep}signin=failed{hash}");
        return Ok((
            StatusCode::SEE_OTHER,
            [(
                header::LOCATION,
                HeaderValue::from_str(&back).unwrap_or_else(|_| HeaderValue::from_static("/")),
            )],
        )
            .into_response());
    };
    let (id, created) = app.db.account_for_oauth(subject).await.map_err(dbe(&app))?;
    if created {
        app.metrics.accounts_created.fetch_add(1, Ordering::Relaxed);
    }
    let method = q.provider.as_deref().unwrap_or("oauth");
    Ok((
        StatusCode::SEE_OTHER,
        AppendHeaders([
            (header::SET_COOKIE, session_cookie(&app, &h, &id)),
            (header::SET_COOKIE, provider_cookie(&app, &h, method)),
            (
                header::LOCATION,
                HeaderValue::from_str(target).unwrap_or_else(|_| HeaderValue::from_static("/")),
            ),
        ]),
    )
        .into_response())
}

async fn me(State(app): St, h: HeaderMap) -> R<Json<Value>> {
    let id = account(&app, &h, false).await?;
    let e = dbe(&app);
    let balance = app.db.balance(&id).await.map_err(&e)?;
    Ok(Json(json!({
        "balance_micros": balance,
        "keys": app.db.list_api_keys(&id).await.map_err(&e)?,
        "topups": app.db.list_payments(&id).await.map_err(&e)?,
        "services": app.cfg.service_tokens.keys().collect::<Vec<_>>(),
        "signed_in_with": signed_in_with(&h),
    })))
}

async fn delete_me(State(app): St, h: HeaderMap) -> R<Response> {
    let id = account(&app, &h, true).await?;
    let forfeited = app.db.delete_account(&id).await.map_err(dbe(&app))?;
    Ok((
        AppendHeaders([
            (header::SET_COOKIE, clear_cookie()),
            (header::SET_COOKIE, clear_provider_cookie()),
        ]),
        Json(json!({"deleted": true, "forfeited_micros": forfeited})),
    )
        .into_response())
}

#[derive(Deserialize)]
struct NewKey {
    #[serde(default)]
    label: String,
    #[serde(default)]
    services: Vec<String>,
    #[serde(default)]
    limit_micros: Option<i64>,
    /// Last day the key works, YYYY-MM-DD.
    #[serde(default)]
    expires_on: Option<String>,
}

fn clean_label(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().to_string()
}

/// A `YYYY-MM-DD` day that is today or later (UTC).
fn check_expiry(raw: &str) -> R<String> {
    let t = raw.trim();
    let b = t.as_bytes();
    let shape = b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    let bad = || err(StatusCode::BAD_REQUEST, "expires_on must be a date (YYYY-MM-DD), today or later");
    if !shape {
        return Err(bad());
    }
    let (y, m, d): (i64, i64, i64) = (
        t[0..4].parse().map_err(|_| bad())?,
        t[5..7].parse().map_err(|_| bad())?,
        t[8..10].parse().map_err(|_| bad())?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y < 2000 {
        return Err(bad());
    }
    // Days since 1970-01-01 (civil calendar), to compare with today.
    let (yy, mm) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * mm + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < now().div_euclid(86_400) {
        return Err(bad());
    }
    Ok(t.to_string())
}

/// Absent field = leave as is; `null` = clear; a value = set.
fn patch_field<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct KeyPatch {
    #[serde(default)]
    label: Option<String>,
    #[serde(default, deserialize_with = "patch_field")]
    limit_micros: Option<Option<i64>>,
    #[serde(default, deserialize_with = "patch_field")]
    expires_on: Option<Option<String>>,
}

async fn update_key(
    State(app): St,
    h: HeaderMap,
    Path(kid): Path<String>,
    Json(b): Json<KeyPatch>,
) -> R<Json<Value>> {
    let id = account(&app, &h, true).await?;
    let label = b.label.as_deref().map(clean_label);
    if label.as_deref() == Some("") {
        return Err(err(StatusCode::BAD_REQUEST, "a name cannot be empty"));
    }
    let limit = match b.limit_micros {
        Some(l) => Some(check_limit(&app, l)?),
        None => None,
    };
    let expires_on = match b.expires_on {
        Some(Some(d)) => Some(Some(check_expiry(&d)?)),
        Some(None) => Some(None),
        None => None,
    };
    app.db
        .update_api_key(
            &id,
            &kid,
            &crate::db::KeyUpdate { label, limit, expires_on },
        )
        .await
        .map_err(dbe(&app))?;
    let key = app
        .db
        .list_api_keys(&id)
        .await
        .map_err(dbe(&app))?
        .into_iter()
        .find(|k| k.id == kid)
        .ok_or(err(StatusCode::NOT_FOUND, "not found"))?;
    Ok(Json(json!(key)))
}

#[derive(Deserialize)]
struct UsageQuery {
    days: Option<i64>,
}

async fn usage(State(app): St, h: HeaderMap, Query(q): Query<UsageQuery>) -> R<Json<Value>> {
    let id = account(&app, &h, false).await?;
    let days = q.days.unwrap_or(30).clamp(1, 90);
    let rows = app.db.usage(&id, days).await.map_err(dbe(&app))?;
    Ok(Json(json!({
        "days": days,
        "detail_days": app.cfg.ledger_detail_days,
        "rows": rows,
    })))
}

async fn create_key(State(app): St, h: HeaderMap, Json(b): Json<NewKey>) -> R<Json<Value>> {
    let id = account(&app, &h, true).await?;
    let label = clean_label(&b.label);
    for s in &b.services {
        if !app.cfg.service_tokens.contains_key(s) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                &format!("unknown service {s}"),
            ));
        }
    }
    let limit = check_limit(&app, b.limit_micros)?;
    let expires_on = b.expires_on.as_deref().map(check_expiry).transpose()?;
    let (kid, key) = app
        .db
        .create_key(
            &id,
            &crate::db::KeySpec {
                label: label.clone(),
                services: b.services.clone(),
                limit,
                app: None,
                app_origin: None,
                expires_on: expires_on.clone(),
            },
        )
        .await
        .map_err(dbe(&app))?;
    Ok(Json(json!({
        "id": kid,
        "api_key": key,
        "label": label,
        "services": b.services,
        "limit_micros": limit,
        "expires_on": expires_on,
    })))
}

async fn delete_key(State(app): St, h: HeaderMap, Path(kid): Path<String>) -> R<Json<Value>> {
    let id = account(&app, &h, true).await?;
    app.db.delete_api_key(&id, &kid).await.map_err(dbe(&app))?;
    Ok(Json(json!({"deleted": true})))
}

#[derive(Deserialize)]
struct TopupContextQuery {
    app: Option<String>,
    #[serde(rename = "return")]
    return_url: Option<String>,
}

async fn topup_context(
    State(app): St,
    Query(q): Query<TopupContextQuery>,
) -> Json<Value> {
    let reg_app = q
        .app
        .as_deref()
        .map(str::trim)
        .and_then(|id| app.cfg.apps.get(id))
        .map(|a| a.public());
    let other_apps = match &reg_app {
        Some(a) => app.cfg.apps.other_apps(&a.id),
        None => app.cfg.apps.public_list(),
    };
    let valid_return = reg_app
        .as_ref()
        .zip(q.return_url.as_deref())
        .and_then(|(a, r)| app.cfg.apps.validate_return_url(&a.id, r));
    Json(json!({
        "app": reg_app,
        "other_apps": other_apps,
        "return_url": valid_return,
    }))
}

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Deserialize)]
struct NewTopup {
    amount_cents: i64,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    return_url: Option<String>,
    #[serde(default)]
    from_topup_page: bool,
}

async fn create_topup(
    State(app): St,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(b): Json<NewTopup>,
) -> R<Json<Value>> {
    let id = account(&app, &h, true).await?;
    let p = app.provider.as_ref().ok_or(err(
        StatusCode::SERVICE_UNAVAILABLE,
        "payments are not set up yet",
    ))?;
    if b.amount_cents < app.cfg.topup_min_cents || b.amount_cents > app.cfg.topup_max_cents {
        return Err(err(
            StatusCode::BAD_REQUEST,
            &format!(
                "amount must be between {} and {} cents",
                app.cfg.topup_min_cents, app.cfg.topup_max_cents
            ),
        ));
    }
    if !app.topups.allow(&client_key(&h, peer)) {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "too many top-ups, try again later",
        ));
    }
    let app_id = b
        .app
        .as_deref()
        .map(str::trim)
        .filter(|aid| app.cfg.apps.get(aid).is_some())
        .map(str::to_string);
    let valid_return = app_id
        .as_deref()
        .zip(b.return_url.as_deref())
        .and_then(|(aid, r)| app.cfg.apps.validate_return_url(aid, r));
    let pid = ids::random_id("pay_");
    let redirect = if b.from_topup_page {
        let mut qs = Vec::new();
        if let Some(aid) = &app_id {
            qs.push(format!("app={}", pct_encode(aid)));
        }
        if let Some(ret) = &valid_return {
            qs.push(format!("return={}", pct_encode(ret)));
        }
        if qs.is_empty() {
            format!("{}/topup#paid={pid}", app.cfg.public_url)
        } else {
            format!("{}/topup?{}#paid={pid}", app.cfg.public_url, qs.join("&"))
        }
    } else {
        format!("{}/#paid={pid}", app.cfg.public_url)
    };
    let co = p
        .create(&pid, b.amount_cents, &redirect)
        .await
        .map_err(|e| {
            eprintln!("payment backend: {e}");
            err(
                StatusCode::BAD_GATEWAY,
                "the payment provider is unavailable, try again shortly",
            )
        })?;
    app.db
        .insert_payment(
            &pid,
            &id,
            p.name(),
            &co.external_id,
            b.amount_cents * MICROS_PER_CENT,
            Some(&co.checkout_url),
            app_id.as_deref(),
            co.expires_at,
        )
        .await
        .map_err(dbe(&app))?;
    Ok(Json(json!({
        "id": pid,
        "checkout_url": co.checkout_url,
        "status": "pending",
        "app": app_id,
        "return_url": valid_return,
    })))
}

/// Ask the provider about one payment and settle / expire it. Shared by the poller.
pub async fn refresh_payment(
    app: &App,
    provider: &str,
    external_id: &str,
) -> Result<PayStatus, String> {
    let p = app
        .provider
        .as_ref()
        .filter(|p| p.name() == provider)
        .ok_or("provider not configured")?;
    let st = p.status(external_id).await?;
    match st {
        PayStatus::Paid => {
            if let Some(app_opt) = app
                .db
                .settle_payment(provider, external_id)
                .await
                .map_err(|e| format!("{e:?}"))?
            {
                app.metrics.topups_settled.fetch_add(1, Ordering::Relaxed);
                let label = app_opt
                    .as_deref()
                    .filter(|id| app.cfg.apps.get(id).is_some())
                    .unwrap_or("portal")
                    .to_string();
                let mut by_app = app.metrics.topups_by_app.lock().unwrap();
                *by_app.entry(label).or_insert(0) += 1;
            }
        }
        PayStatus::Expired => app
            .db
            .expire_payment(provider, external_id)
            .await
            .map_err(|e| format!("{e:?}"))?,
        PayStatus::Pending | PayStatus::Processing | PayStatus::PaidLate => {}
    }
    Ok(st)
}

async fn get_topup(State(app): St, h: HeaderMap, Path(pid): Path<String>) -> R<Json<Value>> {
    let id = account(&app, &h, false).await?;
    let mut p = app.db.payment(&id, &pid).await.map_err(dbe(&app))?;
    if p.status == "pending" {
        let (prov, ext) = app.db.payment_external(&pid).await.map_err(dbe(&app))?;
        if let Err(e) = refresh_payment(&app, &prov, &ext).await {
            eprintln!("refresh {pid}: {e}");
        }
        p = app.db.payment(&id, &pid).await.map_err(dbe(&app))?;
    }
    Ok(Json(json!(p)))
}

async fn simulate_topup(State(app): St, h: HeaderMap, Path(pid): Path<String>) -> R<Json<Value>> {
    let id = account(&app, &h, true).await?;
    let Some(Provider::Fake(f)) = app.provider.as_ref() else {
        return Err(err(StatusCode::NOT_FOUND, "not found"));
    };
    app.db.payment(&id, &pid).await.map_err(dbe(&app))?;
    let (prov, ext) = app.db.payment_external(&pid).await.map_err(dbe(&app))?;
    f.simulate(&ext);
    refresh_payment(&app, &prov, &ext)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, &e))?;
    Ok(Json(json!(
        app.db.payment(&id, &pid).await.map_err(dbe(&app))?
    )))
}

async fn btcpay_webhook(State(app): St, h: HeaderMap, body: Bytes) -> R<Json<Value>> {
    let p = app
        .provider
        .as_ref()
        .filter(|p| p.name() == "btcpay")
        .ok_or(err(StatusCode::NOT_FOUND, "not found"))?;
    let hook = p
        .verify_webhook(&h, &body)
        .map_err(|e| err(StatusCode::UNAUTHORIZED, &e))?;
    let Some(hook) = hook else {
        return Ok(Json(json!({"ignored": true})));
    };
    if !hook.event_id.is_empty()
        && !app
            .db
            .first_delivery("btcpay", &hook.event_id)
            .await
            .map_err(dbe(&app))?
    {
        return Ok(Json(json!({"duplicate": true})));
    }
    // Never trust the webhook body for money: re-read the invoice from BTCPay.
    let st = refresh_payment(&app, "btcpay", &hook.external_id)
        .await
        .map_err(|e| err(StatusCode::BAD_GATEWAY, &e))?;
    Ok(Json(json!({"status": format!("{st:?}")})))
}

// ── internal (service) handlers ─────────────────────────────────────────────────

fn service(app: &App, h: &HeaderMap) -> R<String> {
    let got = bearer(h).unwrap_or("");
    app.cfg
        .service_tokens
        .iter()
        .find(|(_, t)| ids::ct_eq(t.as_bytes(), got.as_bytes()))
        .map(|(s, _)| s.clone())
        .ok_or(err(StatusCode::UNAUTHORIZED, "unknown service token"))
}

#[derive(Deserialize)]
struct CredReq {
    credential: String,
    #[serde(default)]
    amount_micros: i64,
}

/// (account id, API key id when the credential is a key).
async fn resolve(app: &App, svc: &str, cred: &str) -> R<(String, Option<String>)> {
    let c = ids::parse_credential(cred).ok_or(err(
        StatusCode::UNAUTHORIZED,
        "unknown account number or key",
    ))?;
    app.db.resolve_key(&c, svc).await.map_err(dbe(app))
}

/// Per-service pseudonym of an account (see the module docs).
pub fn subject(pepper: &[u8], svc: &str, account_id: &str) -> String {
    ids::hmac_hex(pepper, &[b"subject:", svc.as_bytes(), b":", account_id.as_bytes()])[..32]
        .to_string()
}

async fn verify(State(app): St, h: HeaderMap, Json(b): Json<CredReq>) -> R<Json<Value>> {
    let svc = service(&app, &h)?;
    let (id, _) = resolve(&app, &svc, &b.credential).await?;
    let bal = app.db.balance(&id).await.map_err(dbe(&app))?;
    Ok(Json(json!({
        "balance_micros": bal,
        "topup_url": app.cfg.public_url,
        "subject": subject(&app.cfg.account_pepper, &svc, &id),
    })))
}

async fn authorize(State(app): St, h: HeaderMap, Json(b): Json<CredReq>) -> R<Json<Value>> {
    let svc = service(&app, &h)?;
    let r = async {
        let (id, key) = resolve(&app, &svc, &b.credential).await?;
        app.db
            .hold_for(&id, key.as_deref(), &svc, b.amount_micros, app.cfg.hold_ttl_secs)
            .await
            .map_err(dbe(&app))
    }
    .await;
    match r {
        Ok(hold) => {
            app.metrics.authorize_ok.fetch_add(1, Ordering::Relaxed);
            Ok(Json(
                json!({"hold_id": hold.id, "held_micros": hold.amount, "balance_micros": hold.balance}),
            ))
        }
        Err(e) => {
            app.metrics.authorize_denied.fetch_add(1, Ordering::Relaxed);
            Err(e)
        }
    }
}

#[derive(Deserialize)]
struct CaptureReq {
    amount_micros: i64,
}

async fn capture(
    State(app): St,
    h: HeaderMap,
    Path(hid): Path<String>,
    Json(b): Json<CaptureReq>,
) -> R<Json<Value>> {
    let svc = service(&app, &h)?;
    let (charged, bal) = app
        .db
        .capture(&hid, &svc, b.amount_micros)
        .await
        .map_err(dbe(&app))?;
    app.metrics
        .captured_micros
        .fetch_add(charged as u64, Ordering::Relaxed);
    Ok(Json(
        json!({"charged_micros": charged, "balance_micros": bal}),
    ))
}

async fn release(State(app): St, h: HeaderMap, Path(hid): Path<String>) -> R<Json<Value>> {
    let svc = service(&app, &h)?;
    let (_, bal) = app.db.capture(&hid, &svc, 0).await.map_err(dbe(&app))?;
    Ok(Json(json!({"charged_micros": 0, "balance_micros": bal})))
}

async fn charge(State(app): St, h: HeaderMap, Json(b): Json<CredReq>) -> R<Json<Value>> {
    let svc = service(&app, &h)?;
    let (id, key) = resolve(&app, &svc, &b.credential).await?;
    let bal = app
        .db
        .charge_for(&id, key.as_deref(), &svc, b.amount_micros)
        .await
        .map_err(dbe(&app))?;
    app.metrics
        .captured_micros
        .fetch_add(b.amount_micros as u64, Ordering::Relaxed);
    Ok(Json(json!({
        "charged_micros": b.amount_micros,
        "balance_micros": bal,
        "subject": subject(&app.cfg.account_pepper, &svc, &id),
    })))
}

/// Same check as the internal /readyz, without details for the public port.
async fn readyz_public(State(app): St) -> StatusCode {
    match app.db.trial_balance().await {
        Ok(0) => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn readyz(State(app): St) -> Response {
    match app.db.trial_balance().await {
        Ok(0) => "ok".into_response(),
        Ok(n) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("ledger out of balance by {n}"),
        )
            .into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("database unavailable: {e:?}"),
        )
            .into_response(),
    }
}

async fn metrics(State(app): St) -> String {
    let m = &app.metrics;
    let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let liability = app.db.total_liability().await.unwrap_or(0);
    let mut out = format!(
        "# TYPE billing_accounts_created_total counter\nbilling_accounts_created_total {}\n\
         # TYPE billing_logins_failed_total counter\nbilling_logins_failed_total {}\n\
         # TYPE billing_authorize_total counter\nbilling_authorize_total{{result=\"ok\"}} {}\nbilling_authorize_total{{result=\"denied\"}} {}\n\
         # TYPE billing_captured_micros_total counter\nbilling_captured_micros_total {}\n\
         # TYPE billing_topups_settled_total counter\nbilling_topups_settled_total {}\n\
         # TYPE billing_liability_micros gauge\nbilling_liability_micros {}\n\
         # TYPE billing_topups_settled_by_app_total counter\n",
        g(&m.accounts_created),
        g(&m.logins_failed),
        g(&m.authorize_ok),
        g(&m.authorize_denied),
        g(&m.captured_micros),
        g(&m.topups_settled),
        liability,
    );
    let by_app = m.topups_by_app.lock().unwrap();
    out.push_str(&format!(
        "billing_topups_settled_by_app_total{{app=\"portal\"}} {}\n",
        by_app.get("portal").copied().unwrap_or(0)
    ));
    for a in app.cfg.apps.public_list() {
        out.push_str(&format!(
            "billing_topups_settled_by_app_total{{app=\"{}\"}} {}\n",
            a.id,
            by_app.get(&a.id).copied().unwrap_or(0)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_app_icon_is_served() {
        // Each icon in APPS_JSON (apps/billing/configmap.yaml) must be served here.
        for name in [
            "trailgraph.svg",
            "product-research.svg",
            "news.svg",
            "portfolio.svg",
        ] {
            let r = icon_asset(Path(name.to_string())).await;
            assert_eq!(r.status(), StatusCode::OK, "{name}");
        }
        let missing = icon_asset(Path("nope.svg".to_string())).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn subjects_are_per_service() {
        let a = subject(b"pepper", "news", "acc_1");
        assert_eq!(a.len(), 32);
        assert_eq!(a, subject(b"pepper", "news", "acc_1"));
        assert_ne!(a, subject(b"pepper", "llm", "acc_1"));
        assert_ne!(a, subject(b"pepper", "news", "acc_2"));
        assert_ne!(a, subject(b"other", "news", "acc_1"));
    }

    #[test]
    fn sessions() {
        let t = sign_session(b"k", "acc_1", 100);
        assert_eq!(verify_session(b"k", &t, 50).as_deref(), Some("acc_1"));
        assert!(verify_session(b"k", &t, 101).is_none());
        assert!(verify_session(b"other", &t, 50).is_none());
        assert!(verify_session(b"k", &t.replace("acc_1", "acc_2"), 50).is_none());
    }

    #[test]
    fn cookies_and_bearer() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; bs=tok; c=3".parse().unwrap());
        h.insert(header::AUTHORIZATION, "Bearer  bk_x ".parse().unwrap());
        assert_eq!(cookie_value(&h, "bs").as_deref(), Some("tok"));
        assert_eq!(bearer(&h), Some("bk_x"));
        let peer: SocketAddr = "10.0.0.1:1".parse().unwrap();
        assert_eq!(client_key(&h, peer), "10.0.0.1");
        h.insert("x-forwarded-for", "1.2.3.4, 10.0.0.2".parse().unwrap());
        assert_eq!(client_key(&h, peer), "1.2.3.4");
    }

    #[test]
    fn sign_in_method_cookie() {
        let mut h = HeaderMap::new();
        assert_eq!(signed_in_with(&h), None);
        h.insert(header::COOKIE, "bs=tok; bp=github".parse().unwrap());
        assert_eq!(signed_in_with(&h).as_deref(), Some("github"));
        h.insert(header::COOKIE, "bp=<script>".parse().unwrap());
        assert_eq!(signed_in_with(&h), None);
    }

    #[tokio::test]
    async fn key_limits_are_bounded() {
        let app = test_app().await;
        assert_eq!(check_limit(&app, None).ok(), Some(None));
        assert_eq!(check_limit(&app, Some(0)).ok(), Some(Some(0)));
        assert_eq!(check_limit(&app, Some(5_000_000)).ok(), Some(Some(5_000_000)));
        assert!(check_limit(&app, Some(-1)).is_err());
        assert!(check_limit(&app, Some(50_000 * MICROS_PER_CENT + 1)).is_err());
        let v = provider_cookie(&app, &HeaderMap::new(), "evil;x=1");
        assert!(v.to_str().unwrap().starts_with("bp=oauth;"));
    }

    #[test]
    fn oauth_next_sanitization() {
        assert_eq!(sanitize_next(None), "/");
        assert_eq!(sanitize_next(Some("/?connect=trailgraph")), "/?connect=trailgraph");
        assert_eq!(sanitize_next(Some("https://evil.example")), "/");
        assert_eq!(sanitize_next(Some("//evil.example")), "/");
        assert_eq!(sanitize_next(Some("/bad\r\nheader")), "/");
    }

    async fn test_app() -> Arc<App> {
        let apps = crate::apps::AppRegistry::parse_json(
            r#"[
              {
                "id": "trailgraph",
                "name": "TrailGraph",
                "description": "Trail maps to GPS.",
                "icon": "/icons/trailgraph.svg",
                "allowed_origins": ["https://trailgraph.packetwraith.site", "http://trailgraph.home.arpa"],
                "allowed_return_prefixes": ["https://trailgraph.packetwraith.site/", "http://trailgraph.home.arpa/"],
                "default_scopes": ["llm"]
              },
              {
                "id": "product-research",
                "name": "Product Research",
                "description": "Research engine.",
                "icon": "/icons/product-research.svg",
                "allowed_origins": ["https://research.packetwraith.site"],
                "allowed_return_prefixes": ["https://research.packetwraith.site/"],
                "default_scopes": ["llm"]
              }
            ]"#,
        )
        .unwrap();
        let cfg = Config {
            listen: "127.0.0.1:0".into(),
            internal_listen: "127.0.0.1:0".into(),
            internal_tls: None,
            database_url: "postgres://u:p@127.0.0.1:5432/db".into(),
            db_pool_size: 1,
            account_pepper: b"pepper-pepper-pepper-pepper-pepper".to_vec(),
            session_key: b"session-session-session-session-key".to_vec(),
            service_tokens: [("llm".into(), "tok_123456789012345678901234".into())].into(),
            public_url: "https://account.packetwraith.site".into(),
            payment_backend: "fake".into(),
            btcpay_url: None,
            btcpay_store_id: None,
            btcpay_api_key: None,
            btcpay_webhook_secret: None,
            topup_min_cents: 100,
            topup_max_cents: 50_000,
            topup_presets: vec![500, 1000, 2500],
            hold_ttl_secs: 900,
            session_ttl_secs: 3600,
            payment_retention_days: 30,
            ledger_detail_days: 90,
            inactive_purge_days: 365,
            accounts_per_ip_per_hour: 5,
            accounts_global_per_hour: 120,
            insecure_cookies: true,
            apps,
            oauth_enabled: false,
            oauth_user_header: "remote-user".into(),
            services: vec![],
            legacy_hosts: vec!["pay.packetwraith.site".into()],
            llm_api_url: "https://llm.packetwraith.site/v1".into(),
        };
        let db = Db::connect(&cfg.database_url, 1, cfg.account_pepper.clone()).await.unwrap();
        let provider = crate::pay::Provider::from_config(&cfg).unwrap();
        Arc::new(App::new(cfg, db, provider))
    }

    async fn spawn_public(app: Arc<App>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                public_router(app).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn apps_and_connect_endpoints() {
        let app = test_app().await;
        let base = spawn_public(app).await;
        let http = reqwest::Client::new();

        // GET /api/v1/apps returns only public fields
        let apps: Value = http
            .get(format!("{base}/api/v1/apps"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let arr = apps.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0], json!({
            "id": "trailgraph",
            "name": "TrailGraph",
            "description": "Trail maps to GPS.",
            "icon": "/icons/trailgraph.svg",
            "domain": "trailgraph.packetwraith.site",
        }));
        assert!(arr[0].get("allowed_origins").is_none());

        // SVG icon route
        let svg = http
            .get(format!("{base}/icons/trailgraph.svg"))
            .send()
            .await
            .unwrap();
        assert_eq!(svg.status(), 200);
        assert!(svg.text().await.unwrap().contains("<svg"));

        // Valid TrailGraph connect query (legacy origin + services)
        let ok: Value = http
            .get(format!("{base}/api/v1/connect?connect=trailgraph&origin=https://trailgraph.packetwraith.site&services=llm"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok["valid"], true);
        assert_eq!(ok["app"]["name"], "TrailGraph");
        assert_eq!(ok["target_origin"], "https://trailgraph.packetwraith.site");
        assert!(ok["return_url"].is_null());

        // Redirect mode: a return URL is kept only on the origin that gets the key.
        for (ret, want) in [
            ("https://trailgraph.packetwraith.site/map?x=1", json!("https://trailgraph.packetwraith.site/map?x=1")),
            ("https://evil.example/", Value::Null),
            ("http://trailgraph.home.arpa/", Value::Null),
        ] {
            let v: Value = http
                .get(format!("{base}/api/v1/connect"))
                .query(&[
                    ("connect", "trailgraph"),
                    ("origin", "https://trailgraph.packetwraith.site"),
                    ("return", ret),
                ])
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(v["return_url"], want, "{ret}");
        }

        // Unregistered origin is rejected
        let bad_origin: Value = http
            .get(format!("{base}/api/v1/connect?connect=trailgraph&origin=https://evil.example"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_origin["valid"], false);

        // Unknown app id never echoes the raw parameter
        let unknown_raw = "EvilAppName123";
        let unknown_res = http
            .get(format!("{base}/api/v1/connect?connect={unknown_raw}&origin=https://evil.example"))
            .send()
            .await
            .unwrap();
        let text = unknown_res.text().await.unwrap();
        assert!(!text.contains(unknown_raw));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["valid"], false);
        assert_eq!(v["apps"].as_array().unwrap().len(), 2);

        // Portal HTML title stays static regardless of query parameter
        let html = http
            .get(format!("{base}/?connect={unknown_raw}"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(html.contains("<title>PacketWraith Account</title>"));
        assert!(!html.contains(unknown_raw));
    }

    #[tokio::test]
    async fn legacy_host_redirects_page_loads_only() {
        let app = test_app().await;
        let base = spawn_public(app.clone()).await;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let get = |path: &str, host: &str| {
            http.get(format!("{base}{path}")).header("host", host).send()
        };
        let r = get("/topup?app=news", "pay.packetwraith.site").await.unwrap();
        assert_eq!(r.status(), 308);
        assert_eq!(
            r.headers()["location"],
            "https://account.packetwraith.site/topup?app=news"
        );
        let r = get("/?connect=trailgraph&origin=x", "pay.packetwraith.site").await.unwrap();
        assert_eq!(r.status(), 200);
        let r = get("/api/v1/config", "pay.packetwraith.site").await.unwrap();
        assert_eq!(r.status(), 200);
        let r = get("/", "account.packetwraith.site").await.unwrap();
        assert_eq!(r.status(), 200);
    }

    #[tokio::test]
    async fn failed_oauth_goes_back_with_a_flag_before_the_fragment() {
        let mut app = Arc::try_unwrap(test_app().await).ok().unwrap();
        app.cfg.oauth_enabled = true;
        let base = spawn_public(Arc::new(app)).await;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for (next, want) in [("/#/home", "/?signin=failed#/home"), ("/?connect=news", "/?connect=news&signin=failed")] {
            let r = http
                .get(format!("{base}/api/v1/login/oauth"))
                .query(&[("provider", "github"), ("next", next)])
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 303);
            assert_eq!(r.headers()["location"], want);
        }
    }

    #[test]
    fn key_expiry_dates() {
        assert!(check_expiry("2999-12-31").is_ok());
        for bad in ["2000-01-01", "2999-13-01", "2999-1-01", "tomorrow", "2999-01-01T00", ""] {
            assert!(check_expiry(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn topup_page_and_open_redirect_protection() {
        let app = test_app().await;
        let base = spawn_public(app.clone()).await;
        let http = reqwest::Client::new();

        // /topup HTML + JS served cleanly under CSP
        let res = http
            .get(format!("{base}/topup?app=trailgraph&return=https://evil.example/"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200);
        let html = res.text().await.unwrap();
        assert!(html.contains("<title>PacketWraith Account</title>"));
        assert!(!html.contains("evil.example"));

        let js = http.get(format!("{base}/app.js")).send().await.unwrap();
        assert_eq!(js.status(), 200);

        // Valid return prefix accepted
        let ok: Value = http
            .get(format!(
                "{base}/api/v1/topup-context?app=trailgraph&return=https%3A%2F%2Ftrailgraph.packetwraith.site%2Fmap"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ok["app"]["name"], "TrailGraph");
        assert_eq!(ok["other_apps"][0]["name"], "Product Research");
        assert_eq!(ok["return_url"], "https://trailgraph.packetwraith.site/map");

        // Open-redirect tricks rejected
        for bad in [
            "https://evil.example/",
            "//evil.example/path",
            "javascript:alert(1)",
            "https://trailgraph.packetwraith.site.evil.example/",
            "https://trailgraph.packetwraith.site@evil.example/",
            "https://trailgraph.packetwraith.site/%2f..%2fevil",
        ] {
            let v: Value = http
                .get(format!("{base}/api/v1/topup-context"))
                .query(&[("app", "trailgraph"), ("return", bad)])
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert!(v["return_url"].is_null(), "open redirect accepted for {bad}");
        }

        // Per-app counter formatting
        {
            let mut m = app.metrics.topups_by_app.lock().unwrap();
            m.insert("trailgraph".into(), 3);
        }
        let body = metrics(State(app)).await;
        assert!(body.contains("billing_topups_settled_by_app_total{app=\"trailgraph\"} 3"));
        assert!(body.contains("billing_topups_settled_by_app_total{app=\"portal\"} 0"));
        assert!(body.contains("billing_liability_micros "));
    }
}
