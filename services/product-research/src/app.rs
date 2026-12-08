//! Shared state + the metering core used identically by REST, MCP and the UI:
//!   authorize()  → who pays (API key hold, L402 token, internal token, free)
//!   settle()     → charge actual usage, refund the rest, log usage
//! and the access policy that keeps the web UI off the public tunnel.

use crate::billing::{self, Billing};
use crate::config::Config;
use crate::db::{ApiKey, Db, Price, Usage, random_id};
use crate::llm::Tokens;
use crate::research::Engine;
use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Default)]
pub struct Metrics {
    pub requests: AtomicU64,
    pub research_ok: AtomicU64,
    pub research_failed: AtomicU64,
    pub credits_charged: AtomicU64,
    pub l402_challenges: AtomicU64,
    pub l402_redeemed: AtomicU64,
    pub ui_blocked_public: AtomicU64,
}

pub struct Job {
    pub created: i64,
    pub events: Vec<Value>,
    pub done: bool,
    pub tx: broadcast::Sender<Value>,
}

pub struct App {
    pub cfg: Config,
    pub db: Db,
    pub billing: Arc<Billing>,
    pub engine: Arc<Engine>,
    pub metrics: Metrics,
    pub jobs: Mutex<HashMap<String, Job>>,
    /// Self-service key creation: (window start, count) — 30 keys / hour.
    pub key_bucket: Mutex<(i64, u32)>,
}

pub fn ct_eq(a: &str, b: &str) -> bool {
    billing::l402::ct_eq(a.as_bytes(), b.as_bytes())
}

pub fn bearer(h: &HeaderMap) -> Option<&str> {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
}

/// True when a request came through the Cloudflare tunnel (directly or via the
/// Traefik edge route) or names a public hostname. Fails towards "public": a LAN
/// client that adds a CF header only restricts itself.
pub fn is_public_request(suffixes: &[String], h: &HeaderMap) -> bool {
    if ["cf-connecting-ip", "cf-ray", "cf-ipcountry", "cf-visitor"]
        .iter()
        .any(|k| h.contains_key(*k))
    {
        return true;
    }
    let host_of = |k: &str| {
        h.get(k)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase()
            })
            .unwrap_or_default()
    };
    [host_of("host"), host_of("x-forwarded-host")]
        .iter()
        .any(|host| {
            !host.is_empty()
                && suffixes.iter().any(|s| {
                    host == s || host.ends_with(&format!(".{}", s.trim_start_matches('.')))
                })
        })
}

pub enum Payer {
    Free,
    Internal,
    Key(ApiKey),
    L402 { payment_hash: String, credits: i64 },
}

impl Payer {
    pub fn label(&self) -> String {
        match self {
            Payer::Free => "free".into(),
            Payer::Internal => "internal".into(),
            Payer::Key(k) => format!("key:{}", k.id),
            Payer::L402 { payment_hash, .. } => {
                format!("l402:{}", &payment_hash[..16.min(payment_hash.len())])
            }
        }
    }
}

pub struct Charge {
    pub payer: Payer,
    pub request_id: String,
    pub endpoint: String,
    pub price: Price,
    pub held: i64,
    pub started: std::time::Instant,
}

pub enum Denied {
    /// 402 + L402 challenge (no credentials, or a used/invalid token).
    PaymentRequired {
        challenge: Option<Box<billing::Challenge>>,
        reason: String,
        credits: i64,
    },
    /// 402 for an API key without enough balance.
    Insufficient {
        balance: i64,
        needed: i64,
    },
    Unauthorized(String),
    Unavailable(String),
}

impl Denied {
    /// HTTP response for REST. MCP wraps the same data in a JSON-RPC error.
    pub fn into_response_with(self, rpc_id: Option<Value>) -> Response {
        let (status, body, www) = self.parts();
        let body = match rpc_id {
            Some(id) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32001, "message": body["error"], "data": body}})
            }
            None => body,
        };
        let mut r = (status, Json(body)).into_response();
        for w in www {
            if let Ok(v) = HeaderValue::from_str(&w) {
                r.headers_mut().append("www-authenticate", v);
            }
        }
        r
    }

    pub fn parts(self) -> (StatusCode, Value, Vec<String>) {
        match self {
            Denied::PaymentRequired {
                challenge: Some(c),
                reason,
                credits,
            } => {
                let www = billing::l402::www_authenticate(&c.macaroon, &c.bolt11).to_vec();
                (
                    StatusCode::PAYMENT_REQUIRED,
                    json!({
                        "error": "payment required",
                        "reason": reason,
                        "credits": credits,
                        "amount_sat": c.amount_sat,
                        "invoice": c.bolt11,
                        "macaroon": c.macaroon.to_base64(),
                        "payment_id": c.intent_id,
                        "how": "Pay the invoice, then retry the same request with `Authorization: L402 <macaroon>:<preimage-hex>`. Or use a prepaid key: POST /api/v1/billing/keys, then `Authorization: Bearer pr_live_...`."
                    }),
                    www,
                )
            }
            Denied::PaymentRequired {
                challenge: None,
                reason,
                credits,
            } => (
                StatusCode::PAYMENT_REQUIRED,
                json!({"error": "payment required", "reason": reason, "credits": credits,
                       "how": "Use a prepaid API key: `Authorization: Bearer pr_live_...`"}),
                vec![],
            ),
            Denied::Insufficient { balance, needed } => (
                StatusCode::PAYMENT_REQUIRED,
                json!({"error": "insufficient credits", "balance": balance, "needed": needed,
                       "how": "Top up: POST /api/v1/billing/topup {\"method\":\"lightning\",\"amount\":<credits>}"}),
                vec![],
            ),
            Denied::Unauthorized(m) => (StatusCode::UNAUTHORIZED, json!({"error": m}), vec![]),
            Denied::Unavailable(m) => {
                (StatusCode::SERVICE_UNAVAILABLE, json!({"error": m}), vec![])
            }
        }
    }
}

impl App {
    /// Estimate first (shown to callers before they pay), then decide who pays.
    pub async fn authorize(
        &self,
        h: &HeaderMap,
        endpoint: &str,
        depth: &str,
        items: usize,
    ) -> Result<Charge, Denied> {
        self.metrics.requests.fetch_add(1, Ordering::Relaxed);
        let price = self
            .db
            .price(endpoint.into())
            .await
            .map_err(|e| Denied::Unavailable(e.to_string()))?;
        let est =
            billing::estimate_credits(&price, billing::estimate_tokens(endpoint, depth, items));
        let request_id = random_id("req_");
        let mk = |payer, held| Charge {
            payer,
            request_id: request_id.clone(),
            endpoint: endpoint.into(),
            price: price.clone(),
            held,
            started: std::time::Instant::now(),
        };
        if !self.cfg.billing_enabled {
            return Ok(mk(Payer::Free, 0));
        }
        let auth = h
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim();
        if let Some(tok) = bearer(h) {
            if self.cfg.internal_tokens.iter().any(|t| ct_eq(t, tok)) {
                return Ok(mk(Payer::Internal, 0));
            }
            if tok.starts_with("pr_live_") {
                let key = self
                    .db
                    .find_api_key(tok.to_string())
                    .await
                    .map_err(|e| Denied::Unavailable(e.to_string()))?
                    .ok_or_else(|| Denied::Unauthorized("unknown or revoked API key".into()))?;
                if est == 0 {
                    return Ok(mk(Payer::Key(key), 0));
                }
                return match self.db.hold(key.id.clone(), request_id.clone(), est).await {
                    Ok(_) => Ok(mk(Payer::Key(key), est)),
                    Err(crate::db::DbError::Insufficient { balance, needed }) => {
                        Err(Denied::Insufficient { balance, needed })
                    }
                    Err(e) => Err(Denied::Unavailable(e.to_string())),
                };
            }
            return Err(Denied::Unauthorized("invalid bearer token".into()));
        }
        if auth.starts_with("L402 ") || auth.starts_with("LSAT ") {
            return match self.billing.redeem_l402(auth, est).await {
                Ok((payment_hash, credits)) => {
                    self.metrics.l402_redeemed.fetch_add(1, Ordering::Relaxed);
                    Ok(mk(
                        Payer::L402 {
                            payment_hash,
                            credits,
                        },
                        credits,
                    ))
                }
                Err(reason) => Err(self.challenge(endpoint, est, reason).await),
            };
        }
        if est == 0 {
            return Ok(mk(Payer::Free, 0));
        }
        Err(self.challenge(endpoint, est, "no credentials".into()).await)
    }

    async fn challenge(&self, endpoint: &str, credits: i64, reason: String) -> Denied {
        if !self.billing.l402_available() {
            return Denied::PaymentRequired {
                challenge: None,
                reason,
                credits,
            };
        }
        match self.billing.l402_challenge(endpoint, credits).await {
            Ok(c) => {
                self.metrics.l402_challenges.fetch_add(1, Ordering::Relaxed);
                Denied::PaymentRequired {
                    challenge: Some(Box::new(c)),
                    reason,
                    credits,
                }
            }
            Err(e) => Denied::Unavailable(format!("payment backend error: {e}")),
        }
    }

    /// Charge for a finished request. Failures are free for key holders (hold
    /// refunded) and give L402 payers their token back for a retry.
    /// Returns (charged, remaining balance for API keys).
    pub async fn settle(
        &self,
        c: &Charge,
        model: &str,
        tokens: Tokens,
        ok: bool,
    ) -> (i64, Option<i64>) {
        let actual = if ok {
            billing::actual_credits(&c.price, tokens.total())
        } else {
            0
        };
        let (charged, remaining) = match &c.payer {
            Payer::Key(k) if c.held > 0 => {
                let charged = actual.min(c.held);
                match self
                    .db
                    .settle(k.id.clone(), c.request_id.clone(), c.held, charged)
                    .await
                {
                    Ok(bal) => (charged, Some(bal)),
                    Err(e) => {
                        eprintln!("ledger: settle {} failed: {e}", c.request_id);
                        (0, None)
                    }
                }
            }
            Payer::Key(k) => (0, self.db.balance(k.id.clone()).await.ok()),
            Payer::L402 {
                payment_hash,
                credits,
            } => {
                if ok {
                    (*credits, None)
                } else {
                    let _ = self.db.restore_l402(payment_hash.clone()).await;
                    (0, None)
                }
            }
            _ => (0, None),
        };
        self.metrics
            .credits_charged
            .fetch_add(charged.max(0) as u64, Ordering::Relaxed);
        let _ = self
            .db
            .log_usage(Usage {
                payer: c.payer.label(),
                endpoint: c.endpoint.clone(),
                model: model.into(),
                prompt_tokens: tokens.prompt,
                completion_tokens: tokens.completion,
                credits: charged,
                status: if ok { "ok".into() } else { "error".into() },
                duration_ms: c.started.elapsed().as_millis() as i64,
            })
            .await;
        (charged, remaining)
    }

    pub fn billing_headers(r: &mut Response, c: &Charge, charged: i64, remaining: Option<i64>) {
        let h = r.headers_mut();
        h.insert(
            "x-request-id",
            HeaderValue::from_str(&c.request_id).unwrap_or(HeaderValue::from_static("")),
        );
        h.insert("x-credits-charged", HeaderValue::from(charged));
        if let Some(rem) = remaining {
            h.insert("x-credits-remaining", HeaderValue::from(rem));
        }
    }

    pub fn metrics_text(&self) -> String {
        let m = &self.metrics;
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        format!(
            "# TYPE product_research_requests_total counter\nproduct_research_requests_total {}\n\
             # TYPE product_research_runs_total counter\nproduct_research_runs_total{{result=\"ok\"}} {}\nproduct_research_runs_total{{result=\"error\"}} {}\n\
             # TYPE product_research_credits_charged_total counter\nproduct_research_credits_charged_total {}\n\
             # TYPE product_research_l402_total counter\nproduct_research_l402_total{{event=\"challenge\"}} {}\nproduct_research_l402_total{{event=\"redeemed\"}} {}\n\
             # TYPE product_research_ui_blocked_public_total counter\nproduct_research_ui_blocked_public_total {}\n\
             # TYPE product_research_research_slots_free gauge\nproduct_research_research_slots_free {}\n",
            g(&m.requests),
            g(&m.research_ok),
            g(&m.research_failed),
            g(&m.credits_charged),
            g(&m.l402_challenges),
            g(&m.l402_redeemed),
            g(&m.ui_blocked_public),
            self.engine.slots.available_permits()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_detection() {
        let mut cfg = Config::from_env();
        cfg.public_host_suffixes = vec!["packetwraith.site".into()];
        let mut h = HeaderMap::new();
        h.insert("host", "product-research.home.arpa".parse().unwrap());
        assert!(!is_public_request(&cfg.public_host_suffixes, &h));
        h.insert("host", "research.packetwraith.site:443".parse().unwrap());
        assert!(is_public_request(&cfg.public_host_suffixes, &h));
        let mut h = HeaderMap::new();
        h.insert("host", "10.0.0.5:8080".parse().unwrap());
        h.insert("cf-connecting-ip", "203.0.113.9".parse().unwrap());
        assert!(is_public_request(&cfg.public_host_suffixes, &h));
        let mut h = HeaderMap::new();
        h.insert("host", "evilpacketwraith.site".parse().unwrap());
        assert!(!is_public_request(&cfg.public_host_suffixes, &h));
    }
}
