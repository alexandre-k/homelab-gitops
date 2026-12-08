//! MCP over Streamable HTTP (JSON responses), plus the plain HTTP API the CLI uses.
//! Every route except /healthz and /metrics requires `Authorization: Bearer <SENTINEL_API_TOKEN>`.

use crate::app::App;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub const PROTOCOL_VERSION: &str = "2025-06-18";

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/metrics", get(metrics))
        .route(
            "/mcp",
            post(mcp).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .route("/api/pulse", get(api_pulse))
        .route("/api/inspect", get(api_inspect))
        .route("/api/quarantine", post(api_quarantine))
        .route("/api/release", post(api_release))
        .route("/api/approve", post(api_approve))
        .route("/api/emergency-stop", post(api_stop))
        .route("/api/resume", post(api_resume))
        .with_state(app)
}

fn authorized(app: &App, h: &HeaderMap) -> bool {
    let want = &app.api_token;
    if want.is_empty() {
        return false; // fail closed
    }
    let got = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    // constant-time compare
    got.len() == want.len()
        && got
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |a, (x, y)| a | (x ^ y))
            == 0
}

fn tools() -> Value {
    json!([
        {
            "name": "security_pulse",
            "description": "Instant security digest for the homelab: Vaultwarden logins (ok/failed/new IPs/countries, /admin hits), unexpected processes, anomalous outbound/lateral connections and sensitive file access seen by Tetragon, edge scans/5xx spikes, exposed Cloudflare routes, pod restarts and active quarantines. Starts with a one-line verdict. Use for 'is security ok?' or 'check vaultwarden'.",
            "inputSchema": {"type": "object", "properties": {"hours": {"type": "integer", "minimum": 1, "maximum": 24, "default": 24}}},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "inspect_connections",
            "description": "Open TCP connections, recent destinations (internal vs external, flagged), processes started and sensitive file access for one pod or a whole workload. `pod` may be a pod name or a deployment name prefix; omit it for the whole namespace.",
            "inputSchema": {"type": "object", "properties": {"namespace": {"type": "string"}, "pod": {"type": "string"}}, "required": ["namespace"]},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "quarantine_app",
            "description": "EMERGENCY circuit breaker. Isolates a deployment/statefulset with a deny-all NetworkPolicy and restarts its pods (or, with scale_zero, scales it to 0 and pauses Flux for it). Two-step: the first call returns a confirmation code; call again with `confirm` set to that code to act. Always tell the user what will happen and get their explicit OK before the second call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "namespace": {"type": "string"},
                    "deployment": {"type": "string"},
                    "scale_zero": {"type": "boolean", "default": false},
                    "confirm": {"type": "string", "description": "code returned by the first call"}
                },
                "required": ["namespace", "deployment"]
            },
            "annotations": {"destructiveHint": true}
        },
        {
            "name": "release_quarantine",
            "description": "Undo quarantine_app: remove the deny-all NetworkPolicy and restore replicas / Flux reconciliation.",
            "inputSchema": {"type": "object", "properties": {"namespace": {"type": "string"}, "deployment": {"type": "string"}}, "required": ["namespace", "deployment"]},
            "annotations": {"destructiveHint": true}
        },
        {
            "name": "approve_pr",
            "description": "Approve and squash-merge a pull request in the GitOps repo. If CI is still running, enables GitHub auto-merge instead; refuses when checks failed or EMERGENCY_FREEZE is on, unless force=true. Merging deploys the change via Flux, so confirm the PR number with the user first.",
            "inputSchema": {"type": "object", "properties": {"pr_number": {"type": "integer"}, "force": {"type": "boolean", "default": false}}, "required": ["pr_number"]},
            "annotations": {"destructiveHint": true}
        },
        {
            "name": "emergency_stop",
            "description": "EMERGENCY: halt all deployments now. Suspends every Flux Kustomization and HelmRelease, sets EMERGENCY_FREEZE=true on GitHub (stops Renovate auto-merge, disables auto-merge on open PRs) and, if app_name is given (\"namespace/deployment\" or a unique name), isolates it with a deny-all NetworkPolicy and scales it to 0. Use when the user asks to stop/freeze deployments.",
            "inputSchema": {"type": "object", "properties": {"app_name": {"type": "string"}}},
            "annotations": {"destructiveHint": true}
        },
        {
            "name": "resume_deployments",
            "description": "End an emergency stop: EMERGENCY_FREEZE=false and resume the Flux objects emergency_stop suspended. Quarantined apps stay isolated (release_quarantine).",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"destructiveHint": true}
        }
    ])
}

async fn call_tool(app: &App, name: &str, args: &Value) -> Result<String, String> {
    let s = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match name {
        "security_pulse" => Ok(app
            .pulse(args.get("hours").and_then(Value::as_u64).unwrap_or(24))
            .await),
        "inspect_connections" => {
            let ns = s("namespace");
            if ns.is_empty() {
                return Err("namespace is required".into());
            }
            Ok(app.inspect(&ns, &s("pod")).await)
        }
        "quarantine_app" => {
            app.quarantine(
                &s("namespace"),
                &s("deployment"),
                args.get("scale_zero")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                &s("confirm"),
            )
            .await
        }
        "release_quarantine" => app.release(&s("namespace"), &s("deployment")).await,
        "approve_pr" => {
            let pr = args
                .get("pr_number")
                .and_then(Value::as_u64)
                .ok_or("pr_number is required")?;
            app.approve_pr(
                pr,
                args.get("force").and_then(Value::as_bool).unwrap_or(false),
            )
            .await
        }
        "emergency_stop" => Ok(app
            .emergency_stop(
                Some(s("app_name").as_str()).filter(|a| !a.is_empty()),
                "Hermes",
            )
            .await),
        "resume_deployments" => Ok(app.resume("Hermes").await),
        _ => Err(format!("unknown tool {name}")),
    }
}

async fn mcp(State(app): State<Arc<App>>, headers: HeaderMap, Json(req): Json<Value>) -> Response {
    if !authorized(&app, &headers) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if let Some(batch) = req.as_array() {
        let mut out = Vec::new();
        for r in batch {
            if let Some(v) = handle_rpc(&app, r).await {
                out.push(v);
            }
        }
        return if out.is_empty() {
            StatusCode::ACCEPTED.into_response()
        } else {
            Json(Value::Array(out)).into_response()
        };
    }
    match handle_rpc(&app, &req).await {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn handle_rpc(app: &App, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    // Notifications (no id) get no response.
    let id = id?;
    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "sec-sentinel", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Read-only security triage for the homelab (security_pulse, inspect_connections) plus an emergency quarantine_app that requires a confirmation code and the user's explicit approval."
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let name = req["params"]["name"].as_str().unwrap_or("");
            let args = req["params"].get("arguments").cloned().unwrap_or(json!({}));
            Ok(match call_tool(app, name, &args).await {
                Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
                Err(e) => {
                    json!({"content": [{"type": "text", "text": format!("error: {e}")}], "isError": true})
                }
            })
        }
        _ => Err(json!({"code": -32601, "message": format!("method not found: {method}")})),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err(e) => json!({"jsonrpc": "2.0", "id": id, "error": e}),
    })
}

#[derive(Deserialize)]
struct PulseQ {
    hours: Option<u64>,
}
#[derive(Deserialize)]
struct InspectQ {
    namespace: String,
    pod: Option<String>,
}
#[derive(Deserialize)]
struct QuarantineB {
    namespace: String,
    deployment: String,
    #[serde(default)]
    scale_zero: bool,
    #[serde(default)]
    confirm: String,
}

fn text(r: Result<String, String>) -> Response {
    match r {
        Ok(t) => t.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn api_pulse(State(app): State<Arc<App>>, h: HeaderMap, Query(q): Query<PulseQ>) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    app.pulse(q.hours.unwrap_or(24)).await.into_response()
}

async fn api_inspect(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Query(q): Query<InspectQ>,
) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    app.inspect(&q.namespace, q.pod.as_deref().unwrap_or(""))
        .await
        .into_response()
}

async fn api_quarantine(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(b): Json<QuarantineB>,
) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    text(
        app.quarantine(&b.namespace, &b.deployment, b.scale_zero, &b.confirm)
            .await,
    )
}

async fn api_release(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(b): Json<QuarantineB>,
) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    text(app.release(&b.namespace, &b.deployment).await)
}

#[derive(Deserialize)]
struct ApproveB {
    pr_number: u64,
    #[serde(default)]
    force: bool,
}
#[derive(Deserialize, Default)]
struct StopB {
    #[serde(default)]
    app_name: String,
}

async fn api_approve(
    State(app): State<Arc<App>>,
    h: HeaderMap,
    Json(b): Json<ApproveB>,
) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    text(app.approve_pr(b.pr_number, b.force).await)
}

async fn api_stop(State(app): State<Arc<App>>, h: HeaderMap, Json(b): Json<StopB>) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let a = Some(b.app_name.as_str()).filter(|a| !a.is_empty());
    app.emergency_stop(a, "CLI").await.into_response()
}

async fn api_resume(State(app): State<Arc<App>>, h: HeaderMap) -> Response {
    if !authorized(&app, &h) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    app.resume("CLI").await.into_response()
}

async fn metrics(State(app): State<Arc<App>>) -> String {
    let m = &app.metrics;
    let det = app.det.lock().await;
    let flagged = det.events.iter().filter(|e| e.flagged).count();
    let held = det.events.len();
    drop(det);
    format!(
        "# TYPE sec_sentinel_events_total counter\nsec_sentinel_events_total {}\n\
         # TYPE sec_sentinel_tetragon_events_total counter\nsec_sentinel_tetragon_events_total {}\n\
         # TYPE sec_sentinel_alerts_sent_total counter\nsec_sentinel_alerts_sent_total {}\n\
         # TYPE sec_sentinel_alerts_failed_total counter\nsec_sentinel_alerts_failed_total {}\n\
         # TYPE sec_sentinel_loki_errors_total counter\nsec_sentinel_loki_errors_total {}\n\
         # TYPE sec_sentinel_last_poll_ok_timestamp_seconds gauge\nsec_sentinel_last_poll_ok_timestamp_seconds {}\n\
         # TYPE sec_sentinel_events_held gauge\nsec_sentinel_events_held {held}\n\
         # TYPE sec_sentinel_flagged_events gauge\nsec_sentinel_flagged_events {flagged}\n",
        m.events.load(Ordering::Relaxed),
        m.tetragon_events.load(Ordering::Relaxed),
        m.alerts_sent.load(Ordering::Relaxed),
        m.alerts_failed.load(Ordering::Relaxed),
        m.loki_errors.load(Ordering::Relaxed),
        m.last_poll_ok.load(Ordering::Relaxed),
    )
}
