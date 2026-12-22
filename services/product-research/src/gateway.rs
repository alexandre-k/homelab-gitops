//! `product-research gateway` — runs in the `ai-bridge` namespace as `llm-gateway`.
//!
//!  1. LLM proxy: `/v1/*` → llama-swap-upstream (selectorless Service whose
//!     EndpointSlice points at the workstation, or LLM_UPSTREAM_URL). Two ways in:
//!     - `Bearer $LLM_PROXY_API_KEY`: the owner key, unmetered, every /v1 path;
//!     - any other bearer (billing API key or account number) when BILLING_URL is
//!       set: pay-as-you-go, see metering.rs. Only /v1/models, /v1/chat/completions,
//!       /v1/completions and /v1/embeddings are served that way.
//!
//!     Fails closed when neither is configured.
//!  2. `POST /internal/update-upstream` (LAN only, never via the tunnel): HMAC-signed
//!     heartbeat from scripts/sync-llm-endpoint.sh; validates the new IP against
//!     ALLOWED_UPSTREAM_CIDRS, probes it, then patches the EndpointSlice.
//!  3. Probe loop: if the current endpoint stops answering, try PROBE_HOSTNAMES
//!     (router DNS, e.g. `workstation.lan`) and optionally scan the allowed /24 for
//!     a llama-swap on LLM_UPSTREAM_PORT, then repoint the EndpointSlice.

use crate::app::ct_eq;
use crate::config::GatewayConfig;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures_util::TryStreamExt;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;

const SA_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

pub struct Gw {
    cfg: GatewayConfig,
    http: reqwest::Client,
    probe: reqwest::Client,
    k8s: Option<reqwest::Client>,
    seen_sigs: Mutex<VecDeque<(i64, String)>>,
    pub proxied: AtomicU64,
    pub denied: AtomicU64,
    pub updates: AtomicU64,
    pub metered: AtomicU64,
    state: Mutex<Value>,
    billing: Option<Arc<crate::metering::Billing>>,
}

pub fn parse_cidr(c: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip, len) = c.split_once('/').unwrap_or((c, "32"));
    let len: u8 = len.parse().ok().filter(|l| *l <= 32)?;
    Some((ip.parse().ok()?, len))
}
pub fn in_cidr(ip: Ipv4Addr, (net, len): (Ipv4Addr, u8)) -> bool {
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}
fn allowed(cfg: &GatewayConfig, ip: Ipv4Addr) -> bool {
    cfg.allowed_cidrs
        .iter()
        .filter_map(|c| parse_cidr(c))
        .any(|c| in_cidr(ip, c))
}

/// `X-Signature: sha256=hex(HMAC(token, "<X-Timestamp>.<body>"))`, ±60 s.
pub fn verify_sig(
    token: &str,
    ts: &str,
    sig: &str,
    body: &[u8],
    now: i64,
) -> Result<i64, &'static str> {
    let t: i64 = ts.parse().map_err(|_| "bad timestamp")?;
    if (now - t).abs() > 60 {
        return Err("stale timestamp");
    }
    let got = hex::decode(sig.trim().trim_start_matches("sha256="))
        .map_err(|_| "bad signature encoding")?;
    let mut m = Hmac::<Sha256>::new_from_slice(token.as_bytes()).map_err(|_| "bad key")?;
    m.update(ts.as_bytes());
    m.update(b".");
    m.update(body);
    if crate::billing::l402::ct_eq(&m.finalize().into_bytes(), &got) {
        Ok(t)
    } else {
        Err("signature mismatch")
    }
}

impl Gw {
    pub fn new(cfg: GatewayConfig) -> Self {
        let k8s = std::fs::read(format!("{SA_DIR}/ca.crt"))
            .ok()
            .and_then(|pem| {
                reqwest::Certificate::from_pem(&pem).ok().and_then(|c| {
                    reqwest::Client::builder()
                        .add_root_certificate(c)
                        .timeout(Duration::from_secs(10))
                        .build()
                        .ok()
                })
            });
        if k8s.is_none() {
            eprintln!("gateway: no service-account CA; EndpointSlice updates disabled");
        }
        Gw {
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .pool_max_idle_per_host(4)
                .build()
                .expect("client"),
            probe: reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .connect_timeout(Duration::from_millis(800))
                .build()
                .expect("client"),
            k8s,
            billing: cfg.meter.clone().map(|m| {
                Arc::new(
                    crate::metering::Billing::new(m)
                        .unwrap_or_else(|e| panic!("billing client: {e}")),
                )
            }),
            cfg,
            seen_sigs: Mutex::new(VecDeque::new()),
            proxied: AtomicU64::new(0),
            denied: AtomicU64::new(0),
            updates: AtomicU64::new(0),
            metered: AtomicU64::new(0),
            state: Mutex::new(json!({})),
        }
    }

    fn slice_url(&self) -> String {
        format!(
            "https://kubernetes.default.svc/apis/discovery.k8s.io/v1/namespaces/{}/endpointslices/{}",
            self.cfg.namespace, self.cfg.endpointslice
        )
    }
    fn token() -> Result<String, String> {
        std::fs::read_to_string(format!("{SA_DIR}/token"))
            .map(|t| t.trim().to_string())
            .map_err(|e| format!("SA token: {e}"))
    }

    pub async fn current_endpoint(&self) -> Result<(Ipv4Addr, u16), String> {
        let k = self.k8s.as_ref().ok_or("no in-cluster API access")?;
        let v: Value = k
            .get(self.slice_url())
            .bearer_auth(Self::token()?)
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        let ip = v["endpoints"][0]["addresses"][0]
            .as_str()
            .ok_or("EndpointSlice has no address")?;
        let port = v["ports"][0]["port"]
            .as_u64()
            .unwrap_or(self.cfg.upstream_port as u64) as u16;
        Ok((
            ip.parse()
                .map_err(|_| "EndpointSlice address is not IPv4")?,
            port,
        ))
    }

    async fn patch_endpoint(&self, ip: Ipv4Addr, port: u16, reason: &str) -> Result<(), String> {
        let k = self.k8s.as_ref().ok_or("no in-cluster API access")?;
        let body = json!({
            "metadata": {"annotations": {
                "ai-bridge.homelab.dev/updated-at": crate::db::now().to_string(),
                "ai-bridge.homelab.dev/updated-by": reason,
            }},
            "endpoints": [{"addresses": [ip.to_string()], "conditions": {"ready": true}}],
            "ports": [{"name": "http", "port": port, "protocol": "TCP"}]
        });
        k.patch(self.slice_url())
            .bearer_auth(Self::token()?)
            .header("Content-Type", "application/merge-patch+json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| format!("patch EndpointSlice: {e}"))?;
        self.updates.fetch_add(1, Ordering::Relaxed);
        *self.state.lock().await = json!({"ip": ip.to_string(), "port": port, "updated_at": crate::db::now(), "by": reason});
        eprintln!("gateway: llama-swap-upstream -> {ip}:{port} ({reason})");
        Ok(())
    }

    /// A llama-swap / llama-server answers /v1/models with {"data": [...]}.
    async fn is_llama(&self, ip: Ipv4Addr, port: u16) -> bool {
        let mut r = self.probe.get(format!("http://{ip}:{port}/v1/models"));
        if let Some(k) = &self.cfg.upstream_api_key {
            r = r.bearer_auth(k);
        }
        match r.send().await {
            Ok(r) if r.status().is_success() => r
                .json::<Value>()
                .await
                .map(|v| v["data"].is_array())
                .unwrap_or(false),
            _ => false,
        }
    }

    async fn discover(&self) -> Option<Ipv4Addr> {
        let port = self.cfg.upstream_port;
        for h in &self.cfg.probe_hostnames {
            if let Ok(addrs) = tokio::net::lookup_host((h.as_str(), port)).await {
                for a in addrs {
                    if let SocketAddr::V4(v4) = a
                        && allowed(&self.cfg, *v4.ip())
                        && self.is_llama(*v4.ip(), port).await
                    {
                        return Some(*v4.ip());
                    }
                }
            }
        }
        if !self.cfg.probe_subnet_scan {
            return None;
        }
        for (net, len) in self.cfg.allowed_cidrs.iter().filter_map(|c| parse_cidr(c)) {
            if len < 22 {
                eprintln!("gateway: refusing to scan {net}/{len} (needs /22 or smaller)");
                continue;
            }
            let base = u32::from(net) & (u32::MAX << (32 - len));
            let hosts: Vec<Ipv4Addr> = (1..(1u32 << (32 - len)) - 1)
                .map(|i| Ipv4Addr::from(base + i))
                .collect();
            for chunk in hosts.chunks(32) {
                let mut set = tokio::task::JoinSet::new();
                for ip in chunk.iter().copied() {
                    set.spawn(async move {
                        tokio::time::timeout(
                            Duration::from_millis(300),
                            tokio::net::TcpStream::connect((ip, port)),
                        )
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(|_| ip)
                    });
                }
                while let Some(r) = set.join_next().await {
                    if let Ok(Some(ip)) = r
                        && self.is_llama(ip, port).await
                    {
                        return Some(ip);
                    }
                }
            }
        }
        None
    }

    pub async fn probe_loop(self: Arc<Self>) {
        if self.k8s.is_none() || self.cfg.probe_interval_secs == 0 {
            return;
        }
        let mut failures = 0u32;
        loop {
            tokio::time::sleep(Duration::from_secs(self.cfg.probe_interval_secs)).await;
            let healthy = match self.current_endpoint().await {
                Ok((ip, port)) => self.is_llama(ip, port).await,
                Err(e) => {
                    eprintln!("gateway: {e}");
                    false
                }
            };
            failures = if healthy { 0 } else { failures + 1 };
            if failures >= 3 {
                if let Some(ip) = self.discover().await {
                    let _ = self
                        .patch_endpoint(ip, self.cfg.upstream_port, "lan-probe")
                        .await;
                }
                failures = 0;
            }
        }
    }
}

pub fn router(gw: Arc<Gw>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/metrics", get(metrics))
        .route("/internal/update-upstream", post(update_upstream))
        .route("/internal/upstream", get(upstream_status))
        .route(
            "/v1/{*rest}",
            any(proxy).layer(axum::middleware::from_fn(cors)),
        )
        .fallback(|| async { (StatusCode::NOT_FOUND, "not found") })
        .with_state(gw)
}

async fn metrics(State(gw): State<Arc<Gw>>) -> String {
    format!(
        "# TYPE llm_gateway_requests_total counter\nllm_gateway_requests_total{{result=\"proxied\"}} {}\nllm_gateway_requests_total{{result=\"metered\"}} {}\nllm_gateway_requests_total{{result=\"denied\"}} {}\n# TYPE llm_gateway_upstream_updates_total counter\nllm_gateway_upstream_updates_total {}\n",
        gw.proxied.load(Ordering::Relaxed),
        gw.metered.load(Ordering::Relaxed),
        gw.denied.load(Ordering::Relaxed),
        gw.updates.load(Ordering::Relaxed)
    )
}

fn from_tunnel(h: &HeaderMap, suffixes: &[String]) -> bool {
    crate::app::is_public_request(suffixes, h)
}

#[derive(Deserialize)]
struct Update {
    ip: String,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    force: bool,
}

async fn update_upstream(State(gw): State<Arc<Gw>>, headers: HeaderMap, body: Bytes) -> Response {
    if from_tunnel(&headers, &gw.cfg.public_host_suffixes) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    let Some(token) = gw.cfg.sync_token.as_deref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "UPSTREAM_SYNC_TOKEN not configured",
        )
            .into_response();
    };
    let h = |k: &str| {
        headers
            .get(k)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let (ts, sig) = (h("x-timestamp"), h("x-signature"));
    let now = crate::db::now();
    if let Err(e) = verify_sig(token, &ts, &sig, &body, now) {
        gw.denied.fetch_add(1, Ordering::Relaxed);
        return (StatusCode::UNAUTHORIZED, e).into_response();
    }
    {
        let mut seen = gw.seen_sigs.lock().await;
        seen.retain(|(t, _)| now - t <= 120);
        if seen.iter().any(|(_, s)| ct_eq(s, &sig)) {
            return (StatusCode::CONFLICT, "replayed request").into_response();
        }
        seen.push_back((now, sig));
    }
    let u: Update = match serde_json::from_slice(&body) {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")).into_response(),
    };
    let Ok(ip) = u.ip.parse::<Ipv4Addr>() else {
        return (StatusCode::BAD_REQUEST, "ip must be IPv4").into_response();
    };
    if !allowed(&gw.cfg, ip) {
        return (
            StatusCode::FORBIDDEN,
            format!("{ip} is outside ALLOWED_UPSTREAM_CIDRS"),
        )
            .into_response();
    }
    let port = u.port.unwrap_or(gw.cfg.upstream_port);
    if let Ok((cur, cur_port)) = gw.current_endpoint().await
        && cur == ip
        && cur_port == port
    {
        return Json(json!({"changed": false, "ip": ip.to_string(), "port": port})).into_response();
    }
    if !u.force && !gw.is_llama(ip, port).await {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "no llama-swap answering at {ip}:{port}/v1/models (send force=true to override)"
            ),
        )
            .into_response();
    }
    match gw.patch_endpoint(ip, port, "heartbeat").await {
        Ok(()) => {
            Json(json!({"changed": true, "ip": ip.to_string(), "port": port})).into_response()
        }
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

async fn upstream_status(State(gw): State<Arc<Gw>>, headers: HeaderMap) -> Response {
    if from_tunnel(&headers, &gw.cfg.public_host_suffixes) {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    match gw.current_endpoint().await {
        Ok((ip, port)) => Json(json!({"ip": ip.to_string(), "port": port, "healthy": gw.is_llama(ip, port).await, "last_update": *gw.state.lock().await})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, e).into_response(),
    }
}

const HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Browsers call /v1 directly from a page that runs its own assistant (an nsdeploy
/// site with the visitor's key, as with Otari or OpenRouter). Their preflight carries
/// no key, so it is answered before auth, and every reply, errors included, carries
/// the CORS headers. Any origin is fine: the key travels in `Authorization`, never in
/// a cookie, so a page cannot spend a key it was not given.
async fn cors(req: Request, next: axum::middleware::Next) -> Response {
    let mut r = if req.method() == axum::http::Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let h = r.headers_mut();
    for (k, v) in [
        ("access-control-allow-origin", "*"),
        ("access-control-allow-methods", "GET, POST, OPTIONS"),
        (
            "access-control-allow-headers",
            "authorization, content-type, x-stainless-arch, x-stainless-lang, x-stainless-os, \
             x-stainless-package-version, x-stainless-retry-count, x-stainless-runtime, \
             x-stainless-runtime-version, x-stainless-timeout",
        ),
        ("access-control-max-age", "86400"),
    ] {
        h.insert(HeaderName::from_static(k), axum::http::HeaderValue::from_static(v));
    }
    r
}

fn oai_error(status: StatusCode, msg: &str, kind: &str) -> Response {
    (
        status,
        Json(json!({"error": {"message": msg, "type": kind, "code": kind}})),
    )
        .into_response()
}

async fn proxy(State(gw): State<Arc<Gw>>, req: Request) -> Response {
    let got = crate::app::bearer(req.headers()).unwrap_or("").to_string();
    if let Some(want) = gw.cfg.proxy_api_key.as_deref()
        && ct_eq(&got, want)
    {
        let (parts, body) = req.into_parts();
        let stream = body.into_data_stream().map_err(std::io::Error::other);
        return match gw
            .forward(&parts, reqwest::Body::wrap_stream(stream), true)
            .await
        {
            Ok(r) => passthrough(r),
            Err(e) => e,
        };
    }
    if let Some(billing) = gw.billing.clone() {
        return metered(gw, billing, req, got).await;
    }
    gw.denied.fetch_add(1, Ordering::Relaxed);
    if gw.cfg.proxy_api_key.is_none() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "LLM proxy disabled: neither LLM_PROXY_API_KEY nor BILLING_URL is set",
        )
            .into_response();
    }
    let mut r = oai_error(
        StatusCode::UNAUTHORIZED,
        "invalid API key",
        "invalid_request_error",
    );
    r.headers_mut().insert(
        "www-authenticate",
        axum::http::HeaderValue::from_static("Bearer"),
    );
    r
}

impl Gw {
    /// Send a request to llama-swap with the client's headers minus credentials,
    /// cookies and Cloudflare metadata.
    async fn forward(
        &self,
        parts: &axum::http::request::Parts,
        body: reqwest::Body,
        keep_length: bool,
    ) -> Result<reqwest::Response, Response> {
        let path_q = parts
            .uri
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        let url = format!("{}{path_q}", self.cfg.upstream_url);
        let mut out = self.http.request(parts.method.clone(), url);
        for (k, v) in parts.headers.iter() {
            let name = k.as_str();
            if HOP.contains(&name)
                || name == "authorization"
                || name == "cookie"
                || (name == "content-length" && !keep_length)
                || name == "x-api-key"
                || name.starts_with("cf-")
            {
                continue;
            }
            out = out.header(k, v);
        }
        if let Some(k) = &self.cfg.upstream_api_key {
            out = out.bearer_auth(k);
        }
        let r = out.body(body).send().await.map_err(|e| {
            oai_error(
                StatusCode::BAD_GATEWAY,
                &format!("llama-swap unreachable: {e}"),
                "upstream_error",
            )
        })?;
        self.proxied.fetch_add(1, Ordering::Relaxed);
        Ok(r)
    }
}

fn response_head(resp: &reqwest::Response) -> axum::http::response::Builder {
    let mut b = Response::builder().status(resp.status().as_u16());
    for (k, v) in resp.headers().iter() {
        if !HOP.contains(&k.as_str())
            && k.as_str() != "content-length"
            && let Ok(n) = HeaderName::from_bytes(k.as_str().as_bytes())
        {
            b = b.header(n, v.as_bytes());
        }
    }
    b
}

/// Streamed through: SSE token streams from llama-server stay incremental.
fn passthrough(resp: reqwest::Response) -> Response {
    response_head(&resp)
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

fn denied_response(d: crate::metering::Denied) -> Response {
    let status = StatusCode::from_u16(d.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    (status, Json(d.body)).into_response()
}

const METERED: [&str; 3] = ["/v1/chat/completions", "/v1/completions", "/v1/embeddings"];

async fn metered(
    gw: Arc<Gw>,
    billing: Arc<crate::metering::Billing>,
    req: Request,
    credential: String,
) -> Response {
    use crate::metering::{Settlement, StreamMeter, parse_usage, prepare};
    use axum::http::Method;
    if credential.is_empty() {
        gw.denied.fetch_add(1, Ordering::Relaxed);
        return oai_error(
            StatusCode::UNAUTHORIZED,
            &format!("Missing API key. Get one at {}", billing.cfg.topup_url),
            "invalid_api_key",
        );
    }
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    // Listing models is free but still needs a valid credential.
    if parts.method == Method::GET && path == "/v1/models" {
        if let Err(d) = billing.verify(&credential).await {
            gw.denied.fetch_add(1, Ordering::Relaxed);
            return denied_response(d);
        }
        let resp = match gw
            .forward(&parts, reqwest::Body::from(Vec::new()), false)
            .await
        {
            Ok(r) => r,
            Err(e) => return e,
        };
        if !resp.status().is_success() {
            return passthrough(resp);
        }
        let head = response_head(&resp);
        let body = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                return oai_error(
                    StatusCode::BAD_GATEWAY,
                    &format!("litellm: {e}"),
                    "upstream_error",
                );
            }
        };
        let body = filter_models(&billing.cfg.prices, &body).unwrap_or_else(|| body.to_vec());
        return head
            .body(Body::from(body))
            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
    }
    if parts.method != Method::POST || !METERED.contains(&path.as_str()) {
        return oai_error(StatusCode::NOT_FOUND, "not available", "not_found");
    }
    let bytes = match axum::body::to_bytes(body, billing.cfg.max_body_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return oai_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body too large",
                "invalid_request_error",
            );
        }
    };
    let p = match prepare(&path, &bytes, billing.cfg.max_output_tokens) {
        Ok(p) => p,
        Err(e) => return oai_error(StatusCode::BAD_REQUEST, &e, "invalid_request_error"),
    };
    if !billing.cfg.prices.allowed(&p.model) {
        gw.denied.fetch_add(1, Ordering::Relaxed);
        return oai_error(
            StatusCode::NOT_FOUND,
            &format!("model {} is not available with this key", p.model),
            "model_not_found",
        );
    }
    let hold_amount = billing
        .cfg
        .prices
        .cost(&p.model, p.prompt_estimate, p.max_output)
        + billing.cfg.request_fee_micros;
    // A free model (price 0, no request fee) needs a valid key but no money: check
    // the key instead of holding funds, so it works at a $0 balance and with keys
    // limited to free models.
    let hold = if hold_amount <= 0 {
        match billing.verify(&credential).await {
            Ok(()) => String::new(),
            Err(d) => {
                gw.denied.fetch_add(1, Ordering::Relaxed);
                return denied_response(d);
            }
        }
    } else {
        match billing.authorize(&credential, hold_amount).await {
            Ok(h) => h,
            Err(d) => {
                gw.denied.fetch_add(1, Ordering::Relaxed);
                return denied_response(d);
            }
        }
    };
    gw.metered.fetch_add(1, Ordering::Relaxed);
    let mut settle = Settlement {
        billing: billing.clone(),
        hold,
        model: p.model.clone(),
        prompt_estimate: p.prompt_estimate,
        meter: StreamMeter::default(),
        fixed_cost: None,
    };
    let resp = match gw.forward(&parts, reqwest::Body::from(p.body), false).await {
        Ok(r) => r,
        Err(e) => {
            settle.fixed_cost = Some(0); // released on drop
            return e;
        }
    };
    if !resp.status().is_success() {
        settle.fixed_cost = Some(0);
        return passthrough(resp);
    }
    if p.stream {
        let head = response_head(&resp);
        let s = resp.bytes_stream().map_ok(move |chunk| {
            settle.meter.observe(&chunk);
            chunk
        });
        // `settle` lives inside the stream: dropping the stream (end of response or
        // client disconnect) captures what was used.
        return head
            .body(Body::from_stream(s))
            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
    }
    let head = response_head(&resp);
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            return oai_error(
                StatusCode::BAD_GATEWAY,
                &format!("llama-swap: {e}"),
                "upstream_error",
            );
        }
    };
    let usage = serde_json::from_slice::<Value>(&body)
        .ok()
        .as_ref()
        .and_then(parse_usage);
    settle.meter.usage = Some(usage.unwrap_or((p.prompt_estimate, p.max_output)));
    drop(settle);
    head.body(Body::from(body))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

/// Drop the models a metered caller may not use (LLM_PRICES `deny`) from a
/// `/v1/models` reply. `None` when the body is not the expected JSON.
fn filter_models(prices: &crate::metering::Prices, body: &[u8]) -> Option<Vec<u8>> {
    let mut v: Value = serde_json::from_slice(body).ok()?;
    v.get_mut("data")?
        .as_array_mut()?
        .retain(|m| m["id"].as_str().is_some_and(|id| prices.allowed(id)));
    serde_json::to_vec(&v).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_list_hides_denied() {
        let p = crate::metering::Prices::parse(
            "openrouter/free=0/0,openrouter/*:free=0/0,openrouter/*=deny",
        )
        .unwrap();
        let body = br#"{"object":"list","data":[{"id":"lan/default"},{"id":"openrouter/free"},{"id":"openrouter/a/b:free"},{"id":"openrouter/openai/gpt-5"}]}"#;
        let out: Value = serde_json::from_slice(&filter_models(&p, body).unwrap()).unwrap();
        let ids: Vec<&str> = out["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            ["lan/default", "openrouter/free", "openrouter/a/b:free"]
        );
        assert!(filter_models(&p, b"not json").is_none());
    }

    #[tokio::test]
    async fn browsers_may_call_v1() {
        use tower::ServiceExt;
        let app = Router::new().route(
            "/v1/{*rest}",
            any(|| async { (StatusCode::UNAUTHORIZED, "no key") })
                .layer(axum::middleware::from_fn(cors)),
        );
        let pre = axum::http::Request::options("/v1/chat/completions")
            .header("origin", "http://localhost:8080")
            .header("access-control-request-method", "POST")
            .body(Body::empty())
            .unwrap();
        let r = app.clone().oneshot(pre).await.unwrap();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
        assert!(
            r.headers()["access-control-allow-headers"]
                .to_str()
                .unwrap()
                .contains("authorization")
        );
        let post = axum::http::Request::post("/v1/chat/completions")
            .body(Body::empty())
            .unwrap();
        let r = app.oneshot(post).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(r.headers()["access-control-allow-origin"], "*");
    }

    #[test]
    fn cidr_math() {
        let c = parse_cidr("192.168.8.0/24").unwrap();
        assert!(in_cidr("192.168.8.176".parse().unwrap(), c));
        assert!(!in_cidr("192.168.9.1".parse().unwrap(), c));
        assert!(in_cidr(
            "10.1.2.3".parse().unwrap(),
            parse_cidr("0.0.0.0/0").unwrap()
        ));
        assert!(parse_cidr("1.2.3.4/33").is_none());
    }

    #[test]
    fn signature_window() {
        let body = br#"{"ip":"192.168.8.176"}"#;
        let mut m = Hmac::<Sha256>::new_from_slice(b"tok").unwrap();
        m.update(b"1000.");
        m.update(body);
        let sig = format!("sha256={}", hex::encode(m.finalize().into_bytes()));
        assert!(verify_sig("tok", "1000", &sig, body, 1030).is_ok());
        assert!(verify_sig("tok", "1000", &sig, body, 1100).is_err());
        assert!(verify_sig("tok", "1000", &sig, b"{}", 1000).is_err());
    }
}
