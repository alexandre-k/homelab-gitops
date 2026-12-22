//! Pay-as-you-go access to llama-swap through the shared `billing` service.
//!
//! The gateway never sees who a customer is: it forwards the caller's bearer
//! credential (an API key `bk_…` or an account number) to billing, which answers
//! with a hold. After the response it captures the real cost from llama-server's
//! `usage` block and the rest of the hold goes back to the customer.
//!
//!   1. POST /v1/authorize  hold = price(model, prompt estimate, max output tokens)
//!   2. proxy to llama-swap (max_tokens clamped, stream_options.include_usage on)
//!   3. POST /v1/holds/{id}/capture with the actual cost (capped at the hold)
//!
//! If the client disconnects mid-stream the tokens produced so far are charged.
//! If llama-swap fails, the hold is released. Holds that are never settled (pod
//! crash) are released by billing after HOLD_TTL_SECS.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Prices in micro-USD per million tokens: (input, output).
///
/// Keys are exact LiteLLM model names, or patterns with one `*` (`openrouter/*:free`).
/// An exact key wins; otherwise the matching pattern with the most literal characters
/// wins; otherwise `default`. A value of `deny` refuses the model for metered callers
/// (the owner key is not metered and is never refused).
/// (input, output) micro-USD per million tokens; `None` = denied.
pub type Price = Option<(u64, u64)>;

#[derive(Clone, Debug, PartialEq)]
pub struct Prices {
    pub default: (u64, u64),
    pub models: HashMap<String, Price>,
    /// (prefix, suffix, price), from keys containing `*`.
    pub patterns: Vec<(String, String, Price)>,
}

fn usd_to_micros(s: &str) -> Option<u64> {
    let v: f64 = s.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| (v * 1_000_000.0).round() as u64)
}

impl Prices {
    /// `default=0.20/0.60,qwen3-8b=0.10/0.30,openrouter/*:free=0/0,openrouter/*=deny`:
    /// USD per million input/output tokens.
    pub fn parse(s: &str) -> Result<Self, String> {
        let mut p = Prices {
            default: (200_000, 600_000),
            models: HashMap::new(),
            patterns: Vec::new(),
        };
        for item in s.split(',').map(str::trim).filter(|i| !i.is_empty()) {
            let (model, pair) = item
                .split_once('=')
                .ok_or(format!("LLM_PRICES: expected model=in/out, got {item}"))?;
            let model = model.trim();
            let v = if pair.trim() == "deny" {
                None
            } else {
                let (i, o) = pair
                    .split_once('/')
                    .ok_or(format!("LLM_PRICES: expected in/out or deny, got {pair}"))?;
                Some((
                    usd_to_micros(i).ok_or(format!("LLM_PRICES: bad price {i}"))?,
                    usd_to_micros(o).ok_or(format!("LLM_PRICES: bad price {o}"))?,
                ))
            };
            if model == "default" {
                p.default = v.ok_or("LLM_PRICES: default cannot be deny")?;
            } else if let Some((pre, suf)) = model.split_once('*') {
                if suf.contains('*') {
                    return Err(format!("LLM_PRICES: at most one * per key, got {model}"));
                }
                p.patterns.push((pre.to_string(), suf.to_string(), v));
            } else {
                p.models.insert(model.to_string(), v);
            }
        }
        Ok(p)
    }

    /// The price of `model`, or `None` when it is denied.
    pub fn lookup(&self, model: &str) -> Option<(u64, u64)> {
        if let Some(v) = self.models.get(model) {
            return *v;
        }
        self.patterns
            .iter()
            .filter(|(pre, suf, _)| {
                model.len() >= pre.len() + suf.len()
                    && model.starts_with(pre.as_str())
                    && model.ends_with(suf.as_str())
            })
            .max_by_key(|(pre, suf, _)| pre.len() + suf.len())
            .map_or(Some(self.default), |(_, _, v)| *v)
    }

    pub fn allowed(&self, model: &str) -> bool {
        self.lookup(model).is_some()
    }

    pub fn cost(&self, model: &str, input: u64, output: u64) -> i64 {
        // Denied models never reach a hold; price them at default just in case.
        let (pi, po) = self.lookup(model).unwrap_or(self.default);
        let n = (input as u128) * (pi as u128) + (output as u128) * (po as u128);
        n.div_ceil(1_000_000).min(i64::MAX as u128) as i64
    }
}

#[derive(Clone, Debug)]
pub struct MeterConfig {
    pub billing_url: String,
    pub service_token: String,
    pub topup_url: String,
    pub prices: Prices,
    /// max_tokens is clamped to this (and set when the client omits it), which
    /// bounds every hold.
    pub max_output_tokens: u64,
    /// Flat fee per request in micro-USD, added to the token cost.
    pub request_fee_micros: i64,
    pub max_body_bytes: usize,
    /// TLS to billing: CA that signed its certificate, and our client certificate
    /// (mutual TLS), all PEM files from cert-manager. None = plain HTTP (dev only).
    pub tls: Option<BillingTls>,
    /// Local development only: allow BILLING_URL over plain HTTP without TLS files.
    pub allow_plaintext: bool,
}

#[derive(Clone, Debug)]
pub struct BillingTls {
    pub ca_file: String,
    pub cert_file: String,
    pub key_file: String,
}

fn billing_http(tls: Option<&BillingTls>) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(3));
    if let Some(t) = tls {
        let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
        let ca = reqwest::Certificate::from_pem(&read(&t.ca_file)?)
            .map_err(|e| format!("{}: {e}", t.ca_file))?;
        let mut pem = read(&t.cert_file)?;
        pem.push(b'\n');
        pem.extend(read(&t.key_file)?);
        let id =
            reqwest::Identity::from_pem(&pem).map_err(|e| format!("client certificate: {e}"))?;
        // Trust only our private CA for this client, never the public web PKI.
        b = b
            .tls_built_in_root_certs(false)
            .add_root_certificate(ca)
            .identity(id)
            .https_only(true);
    }
    b.build().map_err(|e| e.to_string())
}

/// What we learned from (and changed in) the request body.
#[derive(Debug, PartialEq)]
pub struct Prepared {
    pub body: Vec<u8>,
    pub model: String,
    pub stream: bool,
    pub prompt_estimate: u64,
    pub max_output: u64,
}

/// Rough upper bound of prompt tokens from the JSON body: text is counted at one
/// token per 2 characters, inline images (data: URLs) at 1,500 tokens each. The
/// real number comes back in `usage`; this only sizes the hold.
fn estimate_tokens(v: &Value) -> u64 {
    match v {
        Value::String(s) if s.starts_with("data:") => 1_500,
        Value::String(s) => s.chars().count().div_ceil(2) as u64 + 1,
        Value::Array(a) => a.iter().map(estimate_tokens).sum(),
        Value::Object(o) => o.values().map(estimate_tokens).sum::<u64>() + 4,
        _ => 1,
    }
}

pub fn prepare(path: &str, body: &[u8], max_out: u64) -> Result<Prepared, String> {
    let mut v: Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid JSON body: {e}"))?;
    let o = v.as_object_mut().ok_or("JSON body must be an object")?;
    let model = o
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let embeddings = path.starts_with("/v1/embeddings");
    let prompt_estimate = ["messages", "prompt", "input", "system", "tools"]
        .iter()
        .filter_map(|k| o.get(*k))
        .map(estimate_tokens)
        .sum::<u64>()
        .max(1);
    let mut max_output = 0;
    if !embeddings {
        let asked = ["max_tokens", "max_completion_tokens", "n_predict"]
            .iter()
            .filter_map(|k| o.get(*k).and_then(Value::as_u64))
            .min();
        max_output = asked.unwrap_or(max_out).clamp(1, max_out);
        // One choice only: n > 1 would multiply output beyond the hold.
        o.insert("n".into(), json!(1));
        o.insert("max_tokens".into(), json!(max_output));
        if o.contains_key("max_completion_tokens") {
            o.insert("max_completion_tokens".into(), json!(max_output));
        }
        o.remove("n_predict");
    }
    let stream = o.get("stream").and_then(Value::as_bool).unwrap_or(false);
    if stream {
        o.insert("stream_options".into(), json!({"include_usage": true}));
    }
    Ok(Prepared {
        body: serde_json::to_vec(&v).map_err(|e| e.to_string())?,
        model,
        stream,
        prompt_estimate,
        max_output,
    })
}

/// (prompt_tokens, completion_tokens) from an OpenAI-style `usage` object.
pub fn parse_usage(v: &Value) -> Option<(u64, u64)> {
    let u = v.get("usage")?.as_object()?;
    let p = u.get("prompt_tokens").and_then(Value::as_u64);
    let c = u.get("completion_tokens").and_then(Value::as_u64);
    let t = u.get("total_tokens").and_then(Value::as_u64);
    match (p, c, t) {
        (Some(p), Some(c), _) => Some((p, c)),
        (Some(p), None, _) => Some((p, 0)),
        (None, None, Some(t)) => Some((t, 0)),
        (None, Some(c), _) => Some((0, c)),
        _ => None,
    }
}

/// Watches an SSE token stream for the final `usage` chunk, counting content
/// chunks as a fallback (llama-server sends one token per chunk).
#[derive(Default, Debug)]
pub struct StreamMeter {
    buf: Vec<u8>,
    pub usage: Option<(u64, u64)>,
    pub chunks: u64,
}

impl StreamMeter {
    pub fn observe(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            self.line(&line);
        }
        if self.buf.len() > 1 << 20 {
            self.buf.clear(); // not SSE: stop buffering
        }
    }

    fn line(&mut self, line: &[u8]) {
        let Some(data) = std::str::from_utf8(line)
            .ok()
            .map(str::trim)
            .and_then(|l| l.strip_prefix("data:"))
            .map(str::trim)
        else {
            return;
        };
        if data == "[DONE]" || data.is_empty() {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return;
        };
        if let Some(u) = parse_usage(&v) {
            self.usage = Some(u);
        }
        let has_content = v["choices"].as_array().is_some_and(|c| {
            c.iter()
                .any(|c| !c["delta"].is_null() || !c["text"].is_null())
        });
        if has_content {
            self.chunks += 1;
        }
    }
}

// ── billing client ───────────────────────────────────────────────────────────────

pub struct Billing {
    http: reqwest::Client,
    pub cfg: MeterConfig,
}

/// A refusal from billing, already shaped as an OpenAI-style error for the client.
pub struct Denied {
    pub status: u16,
    pub body: Value,
}

impl Billing {
    pub fn new(cfg: MeterConfig) -> Result<Self, String> {
        if cfg.tls.is_none() {
            if !cfg.allow_plaintext {
                return Err("BILLING_CA_FILE is required (or BILLING_ALLOW_PLAINTEXT=true for local development)".into());
            }
            eprintln!("warning: talking to billing over plain HTTP (development only)");
        }
        Ok(Billing {
            http: billing_http(cfg.tls.as_ref())?,
            cfg,
        })
    }

    fn denied(&self, status: u16, v: &Value) -> Denied {
        let (kind, msg) = match status {
            402 if v["reason"] == "key_limit" => (
                "insufficient_quota",
                format!(
                    "This key reached its spending limit (${:.2}). Free models still work; to raise the limit, connect this site again at {}",
                    v["limit_micros"].as_i64().unwrap_or(0) as f64 / 1e6,
                    self.cfg.topup_url
                ),
            ),
            402 => (
                "insufficient_quota",
                format!(
                    "Not enough credit (balance ${:.4}). Add funds at {}",
                    v["balance_micros"].as_i64().unwrap_or(0) as f64 / 1e6,
                    self.cfg.topup_url
                ),
            ),
            401 => (
                "invalid_api_key",
                format!("Invalid API key. Create one at {}", self.cfg.topup_url),
            ),
            403 => (
                "permission_denied",
                "This key is not allowed to use the LLM API.".into(),
            ),
            _ => (
                "billing_unavailable",
                "Billing is temporarily unavailable, try again shortly.".into(),
            ),
        };
        Denied {
            status: if matches!(status, 401..=403) {
                status
            } else {
                503
            },
            body: json!({"error": {"message": msg, "type": kind, "code": kind}}),
        }
    }

    async fn call(&self, path: &str, body: Value) -> Result<Value, Denied> {
        let r = self
            .http
            .post(format!("{}{path}", self.cfg.billing_url))
            .bearer_auth(&self.cfg.service_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                eprintln!("billing {path}: {e}");
                self.denied(503, &Value::Null)
            })?;
        let st = r.status().as_u16();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if st == 200 {
            Ok(v)
        } else {
            Err(self.denied(st, &v))
        }
    }

    pub async fn verify(&self, credential: &str) -> Result<(), Denied> {
        self.call("/v1/verify", json!({"credential": credential}))
            .await
            .map(|_| ())
    }

    pub async fn authorize(&self, credential: &str, amount: i64) -> Result<String, Denied> {
        let v = self
            .call(
                "/v1/authorize",
                json!({"credential": credential, "amount_micros": amount}),
            )
            .await?;
        v["hold_id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| self.denied(503, &Value::Null))
    }

    pub async fn capture(&self, hold: &str, amount: i64) {
        // Free requests take no hold (see the gateway), so there is nothing to settle.
        if hold.is_empty() || !hold.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return;
        }
        for attempt in 0..3 {
            match self
                .call(
                    &format!("/v1/holds/{hold}/capture"),
                    json!({"amount_micros": amount.max(0)}),
                )
                .await
            {
                Ok(_) => return,
                Err(d) if d.status == 503 && attempt < 2 => {
                    tokio::time::sleep(Duration::from_millis(500 << attempt)).await
                }
                Err(d) => {
                    eprintln!("capture {hold}: {}", d.body);
                    return;
                }
            }
        }
    }
}

/// Settles a hold exactly once, when dropped: at the end of a response or when the
/// client goes away mid-stream.
pub struct Settlement {
    pub billing: Arc<Billing>,
    pub hold: String,
    pub model: String,
    pub prompt_estimate: u64,
    pub meter: StreamMeter,
    /// Some(..) once the final cost is known (non-streaming, or upstream failure).
    pub fixed_cost: Option<i64>,
}

impl Settlement {
    pub fn cost(&self) -> i64 {
        if let Some(c) = self.fixed_cost {
            return c;
        }
        let (i, o) = self
            .meter
            .usage
            .unwrap_or((self.prompt_estimate, self.meter.chunks));
        self.billing.cfg.prices.cost(&self.model, i, o) + self.billing.cfg.request_fee_micros
    }
}

impl Drop for Settlement {
    fn drop(&mut self) {
        let (b, hold, cost) = (
            self.billing.clone(),
            std::mem::take(&mut self.hold),
            self.cost(),
        );
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move { b.capture(&hold, cost).await });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_billing() -> Billing {
        Billing::new(MeterConfig {
            billing_url: "http://127.0.0.1:9".into(),
            service_token: "tok".into(),
            topup_url: "https://pay.example".into(),
            prices: Prices::parse("").unwrap(),
            max_output_tokens: 1000,
            request_fee_micros: 0,
            max_body_bytes: 1000,
            tls: None,
            allow_plaintext: true,
        })
        .unwrap()
    }

    #[test]
    fn key_limit_is_explained() {
        let b = test_billing();
        let d = b.denied(402, &json!({"reason": "key_limit", "limit_micros": 1_000_000}));
        let msg = d.body["error"]["message"].as_str().unwrap();
        assert!(msg.contains("spending limit ($1.00)"), "{msg}");
        let d = b.denied(402, &json!({"balance_micros": 0}));
        assert!(d.body["error"]["message"].as_str().unwrap().starts_with("Not enough credit"));
    }

    #[tokio::test]
    async fn free_requests_settle_nothing() {
        // No hold was taken: capture must not call billing (port 9 would fail slowly).
        let started = std::time::Instant::now();
        test_billing().capture("", 0).await;
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn prices() {
        let p = Prices::parse("default=0.20/0.60, qwen3-8b=0.10/0.30").unwrap();
        assert_eq!(p.default, (200_000, 600_000));
        // 1M in + 1M out at $0.10/$0.30 = $0.40
        assert_eq!(p.cost("qwen3-8b", 1_000_000, 1_000_000), 400_000);
        // 1 token at $0.20/M rounds up to 1 micro-USD
        assert_eq!(p.cost("other", 1, 0), 1);
        assert_eq!(p.cost("other", 0, 0), 0);
        assert!(Prices::parse("x=1").is_err());
        assert!(Prices::parse("x=a/b").is_err());
        assert_eq!(Prices::parse("").unwrap().default, (200_000, 600_000));
    }

    #[test]
    fn price_patterns_and_deny() {
        let p = Prices::parse(
            "default=0.20/0.60,openrouter/free=0/0,openrouter/*:free=0/0,openrouter/*=deny",
        )
        .unwrap();
        // exact key beats the deny pattern
        assert_eq!(p.lookup("openrouter/free"), Some((0, 0)));
        // the longer pattern wins
        assert_eq!(
            p.lookup("openrouter/google/gemma-3-27b-it:free"),
            Some((0, 0))
        );
        assert_eq!(
            p.cost("openrouter/google/gemma-3-27b-it:free", 1000, 1000),
            0
        );
        assert!(!p.allowed("openrouter/openai/gpt-5"));
        // no pattern match: default
        assert!(p.allowed("lan/default"));
        assert_eq!(p.cost("lan/default", 1_000_000, 0), 200_000);
        // prefix and suffix must not overlap
        assert!(Prices::parse("a*a=deny").unwrap().allowed("a"));
        assert!(Prices::parse("default=deny").is_err());
        assert!(Prices::parse("a*b*c=0/0").is_err());
    }

    #[test]
    fn prepare_clamps_and_requests_usage() {
        let p = prepare(
            "/v1/chat/completions",
            br#"{"model":"m","stream":true,"n":4,"max_tokens":99999,"messages":[{"role":"user","content":"hello world"}]}"#,
            4096,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&p.body).unwrap();
        assert_eq!(v["max_tokens"], 4096);
        assert_eq!(v["n"], 1);
        assert_eq!(v["stream_options"]["include_usage"], true);
        assert!(p.stream && p.model == "m" && p.max_output == 4096);
        assert!(p.prompt_estimate >= 6);

        let p = prepare(
            "/v1/chat/completions",
            br#"{"model":"m","messages":[]}"#,
            512,
        )
        .unwrap();
        let v: Value = serde_json::from_slice(&p.body).unwrap();
        assert_eq!(v["max_tokens"], 512);
        assert!(v.get("stream_options").is_none());

        let img = format!(
            r#"{{"model":"vl","messages":[{{"role":"user","content":[{{"type":"image_url","image_url":{{"url":"data:image/png;base64,{}"}}}}]}}]}}"#,
            "A".repeat(100_000)
        );
        let p = prepare("/v1/chat/completions", img.as_bytes(), 512).unwrap();
        assert!(p.prompt_estimate < 2_000, "{}", p.prompt_estimate);

        let p = prepare("/v1/embeddings", br#"{"model":"e","input":"abc"}"#, 512).unwrap();
        assert_eq!(p.max_output, 0);
        assert!(prepare("/v1/chat/completions", b"[1]", 1).is_err());
        assert!(prepare("/v1/chat/completions", b"nope", 1).is_err());
    }

    #[test]
    fn stream_meter() {
        let mut m = StreamMeter::default();
        m.observe(b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\ndata: {\"choi");
        m.observe(b"ces\":[{\"delta\":{\"content\":\"!\"}}]}\n\n");
        assert_eq!((m.chunks, m.usage), (2, None));
        m.observe(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n");
        assert_eq!(m.usage, Some((12, 2)));
        assert_eq!(
            parse_usage(&json!({"usage": {"prompt_tokens": 5, "total_tokens": 5}})),
            Some((5, 0))
        );
        assert_eq!(parse_usage(&json!({"usage": null})), None);
    }
}
