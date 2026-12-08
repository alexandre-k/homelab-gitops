//! Model Context Protocol server over Streamable HTTP at `/mcp`.
//!   - initialize / ping / tools/list are free and need no credentials
//!   - tools/call research_product | compare_products is metered exactly like REST:
//!     Bearer pr_live_ key, internal token (Hermes), or L402 (HTTP 402 + invoice)
//!   - with `Accept: text/event-stream` long tools stream `notifications/progress`
//!     (when the client sent a progressToken) and then the result, as SSE

use crate::app::App;
use crate::research::{CompareRequest, ResearchRequest};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::UnboundedReceiverStream;

pub const PROTOCOL_VERSION: &str = "2025-06-18";
const SUPPORTED: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

pub fn router() -> Router<Arc<App>> {
    Router::new().route(
        "/mcp",
        post(handle)
            // No server-initiated stream: GET is not offered (spec-compliant 405).
            .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
            .delete(|| async { StatusCode::OK }),
    )
}

pub fn tools() -> Value {
    json!([
        {
            "name": "research_product",
            "title": "Research a product",
            "description": "Automated multi-step product research with the local LLM: decomposes the request into searches, gathers live specs/reviews/prices from the configured search backends, then returns a structured buying guide (comparison table, specs, pros/cons, price tiers, recommendation, cited sources) as Markdown plus structured JSON. Billed per call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What to buy, e.g. 'quiet mechanical keyboard for programming under $150'"},
                    "category": {"type": "string", "description": "Optional product category"},
                    "criteria": {"type": "array", "items": {"type": "string"}, "description": "What matters, e.g. ['battery life','weight','price']"},
                    "model": {"type": "string", "description": "llama-swap model id (see list_available_models); default from DEFAULT_LLM_MODEL"},
                    "depth": {"type": "string", "enum": ["quick", "standard", "deep"], "default": "standard"}
                },
                "required": ["query"]
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": true}
        },
        {
            "name": "compare_products",
            "title": "Compare products side by side",
            "description": "Side-by-side structured comparison of 2-6 named products: aligned specs table, pros/cons, price tiers and a recommendation. Billed per call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "items": {"type": "array", "items": {"type": "string"}, "minItems": 2, "maxItems": 6},
                    "criteria": {"type": "array", "items": {"type": "string"}},
                    "model": {"type": "string"}
                },
                "required": ["items"]
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": true}
        },
        {
            "name": "list_available_models",
            "title": "List local LLMs",
            "description": "Models configured in llama-swap on the LLM workstation, which are loaded right now, and the default. Free.",
            "inputSchema": {"type": "object", "properties": {}},
            "annotations": {"readOnlyHint": true}
        }
    ])
}

fn rpc_ok(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}
fn rpc_err(id: &Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}
fn tool_text(text: String, structured: Option<Value>, is_error: bool) -> Value {
    let mut r = json!({"content": [{"type": "text", "text": text}], "isError": is_error});
    if let Some(s) = structured {
        r["structuredContent"] = s;
    }
    r
}

/// DNS-rebinding guard from the MCP spec: a browser Origin must match the Host.
fn origin_ok(h: &HeaderMap) -> bool {
    let Some(origin) = h.get("origin").and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = h.get("host").and_then(|v| v.to_str().ok()).unwrap_or("");
    let o = origin.split("://").nth(1).unwrap_or("");
    !host.is_empty() && o.eq_ignore_ascii_case(host)
}

async fn handle(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    if !origin_ok(&headers) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return Json(rpc_err(&Value::Null, -32700, "parse error")).into_response(),
    };
    if req.is_array() {
        // Batching was removed in 2025-06-18; answer each element without streaming.
        let mut out = Vec::new();
        for r in req.as_array().into_iter().flatten() {
            if r["method"] == "tools/call" {
                out.push(rpc_err(&r["id"], -32600, "tools/call cannot be batched"));
            } else if let Some(v) = simple(&app, r).await {
                out.push(v);
            }
        }
        return if out.is_empty() {
            StatusCode::ACCEPTED.into_response()
        } else {
            Json(Value::Array(out)).into_response()
        };
    }
    if req.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response(); // notification or response
    }
    if req["method"] == "tools/call" {
        return tools_call(app, headers, req).await;
    }
    let mut r = Json(simple(&app, &req).await.unwrap_or(Value::Null)).into_response();
    if req["method"] == "initialize" {
        let sid = crate::db::random_id("mcp_");
        if let Ok(v) = HeaderValue::from_str(&sid) {
            r.headers_mut().insert("mcp-session-id", v);
        }
    }
    r
}

async fn simple(app: &App, req: &Value) -> Option<Value> {
    let id = req.get("id")?;
    Some(match req["method"].as_str().unwrap_or("") {
        "initialize" => {
            let asked = req["params"]["protocolVersion"]
                .as_str()
                .unwrap_or(PROTOCOL_VERSION);
            let v = if SUPPORTED.contains(&asked) {
                asked
            } else {
                PROTOCOL_VERSION
            };
            rpc_ok(
                id,
                json!({
                    "protocolVersion": v,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "product-research", "title": "Product Research", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": format!(
                        "Product research backed by a local LLM. research_product and compare_products are billed per call ({}); list_available_models is free. Prefer depth=quick for simple questions. Present the returned Markdown to the user as-is and keep the cited sources.",
                        if app.cfg.billing_enabled { "API key, internal token or L402" } else { "billing disabled" }
                    )
                }),
            )
        }
        "ping" => rpc_ok(id, json!({})),
        "tools/list" => rpc_ok(id, json!({"tools": tools()})),
        "resources/list" => rpc_ok(id, json!({"resources": []})),
        "prompts/list" => rpc_ok(id, json!({"prompts": []})),
        m => rpc_err(id, -32601, &format!("method not found: {m}")),
    })
}

async fn tools_call(app: Arc<App>, headers: HeaderMap, req: Value) -> Response {
    let id = req["id"].clone();
    let name = req["params"]["name"].as_str().unwrap_or("").to_string();
    let args = req["params"]["arguments"].clone();
    let args = if args.is_null() { json!({}) } else { args };

    if name == "list_available_models" {
        let r = match app.engine.llm.models().await {
            Ok(m) => {
                let lines: Vec<String> = m
                    .iter()
                    .map(|x| {
                        format!(
                            "- `{}`{}{}",
                            x["id"].as_str().unwrap_or(""),
                            if x["loaded"] == true { " (loaded)" } else { "" },
                            if x["default"] == true {
                                " (default)"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect();
                tool_text(
                    format!("Models in llama-swap:\n{}", lines.join("\n")),
                    Some(json!({"models": m})),
                    false,
                )
            }
            Err(e) => tool_text(e, None, true),
        };
        return Json(rpc_ok(&id, r)).into_response();
    }

    enum Job {
        R(ResearchRequest),
        C(CompareRequest),
    }
    let (job, endpoint, depth, items) = match name.as_str() {
        "research_product" => match serde_json::from_value::<ResearchRequest>(args) {
            Ok(mut r) => match r.normalize() {
                Ok(()) => {
                    let d = r.depth.clone();
                    (Job::R(r), "research", d, 0)
                }
                Err(e) => return Json(rpc_ok(&id, tool_text(e, None, true))).into_response(),
            },
            Err(e) => {
                return Json(rpc_err(&id, -32602, &format!("invalid arguments: {e}")))
                    .into_response();
            }
        },
        "compare_products" => match serde_json::from_value::<CompareRequest>(args) {
            Ok(mut c) => match c.normalize() {
                Ok(()) => {
                    let n = c.items.len();
                    (Job::C(c), "compare", String::new(), n)
                }
                Err(e) => return Json(rpc_ok(&id, tool_text(e, None, true))).into_response(),
            },
            Err(e) => {
                return Json(rpc_err(&id, -32602, &format!("invalid arguments: {e}")))
                    .into_response();
            }
        },
        _ => return Json(rpc_err(&id, -32602, &format!("unknown tool {name}"))).into_response(),
    };

    let charge = match app.authorize(&headers, endpoint, &depth, items).await {
        Ok(c) => c,
        Err(d) => return d.into_response_with(Some(id)),
    };

    let token = req["params"]["_meta"]["progressToken"].clone();
    let wants_sse = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|a| a.contains("text/event-stream"));

    let (ptx, prx) = mpsc::unbounded_channel::<Value>();
    let run = {
        let app = app.clone();
        async move {
            let res = match job {
                Job::R(r) => app.engine.research(r, Some(ptx)).await,
                Job::C(c) => app.engine.compare(c, Some(ptx)).await,
            };
            let query = endpoint.to_string();
            match res {
                Ok(out) => {
                    app.metrics.research_ok.fetch_add(1, Ordering::Relaxed);
                    let (charged, remaining) =
                        app.settle(&charge, &out.model, out.tokens, true).await;
                    let rid = crate::db::random_id("rep_");
                    let q = out.report["meta"]["query"]
                        .as_str()
                        .unwrap_or(&query)
                        .to_string();
                    let _ = app
                        .db
                        .save_report(
                            rid.clone(),
                            endpoint.into(),
                            q,
                            out.model.clone(),
                            charge.payer.label(),
                            out.report.clone(),
                        )
                        .await;
                    let mut r = tool_text(out.markdown, Some(out.report), false);
                    r["_meta"] = json!({"report_id": rid, "credits_charged": charged, "credits_remaining": remaining, "request_id": charge.request_id});
                    r
                }
                Err(e) => {
                    app.metrics.research_failed.fetch_add(1, Ordering::Relaxed);
                    app.settle(&charge, "", Default::default(), false).await;
                    tool_text(format!("Research failed (not charged): {e}"), None, true)
                }
            }
        }
    };

    if !wants_sse {
        drop(prx);
        let result = run.await;
        return Json(rpc_ok(&id, result)).into_response();
    }

    // SSE: progress notifications while the pipeline runs, then the response.
    let (otx, orx) = mpsc::unbounded_channel::<Value>();
    let progress_tx = otx.clone();
    tokio::spawn(async move {
        let mut prx = prx;
        while let Some(p) = prx.recv().await {
            if token.is_null() {
                continue;
            }
            let _ = progress_tx.send(json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {
                "progressToken": token, "progress": p["pct"], "total": 100, "message": p["message"]}}));
        }
    });
    tokio::spawn(async move {
        let result = run.await;
        let _ = otx.send(rpc_ok(&id, result));
    });
    let stream = UnboundedReceiverStream::new(orx)
        .map(|v| Ok::<_, Infallible>(Event::default().event("message").data(v.to_string())));
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_guard() {
        let mut h = HeaderMap::new();
        assert!(origin_ok(&h));
        h.insert("host", "product-research.home.arpa".parse().unwrap());
        h.insert(
            "origin",
            "http://product-research.home.arpa".parse().unwrap(),
        );
        assert!(origin_ok(&h));
        h.insert("origin", "https://evil.example".parse().unwrap());
        assert!(!origin_ok(&h));
    }

    #[test]
    fn tool_names() {
        let names: Vec<_> = tools()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "research_product",
                "compare_products",
                "list_available_models"
            ]
        );
    }
}
