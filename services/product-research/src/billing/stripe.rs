//! Stripe Checkout (cards; add `paypay` or others to STRIPE_PAYMENT_METHODS where
//! Stripe offers them for your account). Behind ENABLE_STRIPE=false by default.
//! Webhook: POST /api/v1/billing/webhooks/stripe, events checkout.session.completed,
//! checkout.session.async_payment_succeeded/failed, checkout.session.expired.

use super::{BillingProvider, BoxFut, Invoice, Kind, PayStatus, WebhookEvent, http_client};
use crate::billing::l402::ct_eq;
use crate::config::Config;
use crate::db::now;
use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::Sha256;

const API: &str = "https://api.stripe.com/v1";
const TOLERANCE_SECS: i64 = 300;

pub struct Stripe {
    key: String,
    webhook_secret: Option<String>,
    methods: Vec<String>,
    base_url: String,
    http: reqwest::Client,
}

impl Stripe {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        Ok(Stripe {
            key: cfg
                .stripe_secret_key
                .clone()
                .ok_or("ENABLE_STRIPE=true needs STRIPE_SECRET_KEY")?,
            webhook_secret: cfg.stripe_webhook_secret.clone(),
            methods: cfg.stripe_payment_methods.clone(),
            base_url: cfg.public_base_url.trim_end_matches('/').to_string(),
            http: http_client(None),
        })
    }
}

/// Verify `Stripe-Signature: t=<ts>,v1=<hex>[,v1=...]` over "<ts>.<body>".
pub fn verify_signature(
    secret: &str,
    header: &str,
    body: &[u8],
    now_unix: i64,
) -> Result<(), String> {
    let mut ts = None;
    let mut sigs = Vec::new();
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) => ts = v.parse::<i64>().ok(),
            Some(("v1", v)) => sigs.push(hex::decode(v).unwrap_or_default()),
            _ => {}
        }
    }
    let ts = ts.ok_or("Stripe-Signature without timestamp")?;
    if (now_unix - ts).abs() > TOLERANCE_SECS {
        return Err("Stripe-Signature timestamp outside tolerance".into());
    }
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|e| e.to_string())?;
    m.update(ts.to_string().as_bytes());
    m.update(b".");
    m.update(body);
    let want = m.finalize().into_bytes();
    if sigs.iter().any(|s| ct_eq(s, &want)) {
        Ok(())
    } else {
        Err("Stripe signature mismatch".into())
    }
}

impl BillingProvider for Stripe {
    fn name(&self) -> &'static str {
        "stripe"
    }

    fn create_checkout<'a>(
        &'a self,
        amount_minor: i64,
        currency: &'a str,
        reference: &'a str,
        memo: &'a str,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let mut form: Vec<(String, String)> = vec![
                ("mode".into(), "payment".into()),
                ("client_reference_id".into(), reference.into()),
                ("metadata[intent_id]".into(), reference.into()),
                (
                    "success_url".into(),
                    format!(
                        "{}/api/v1/billing/payments/{reference}?done=1",
                        self.base_url
                    ),
                ),
                (
                    "cancel_url".into(),
                    format!("{}/api/v1/billing/payments/{reference}", self.base_url),
                ),
                ("line_items[0][quantity]".into(), "1".into()),
                (
                    "line_items[0][price_data][currency]".into(),
                    currency.to_ascii_lowercase(),
                ),
                (
                    "line_items[0][price_data][unit_amount]".into(),
                    amount_minor.to_string(),
                ),
                (
                    "line_items[0][price_data][product_data][name]".into(),
                    memo.into(),
                ),
            ];
            for (i, m) in self.methods.iter().enumerate() {
                form.push((format!("payment_method_types[{i}]"), m.clone()));
            }
            let r = self
                .http
                .post(format!("{API}/checkout/sessions"))
                .bearer_auth(&self.key)
                .header("Idempotency-Key", reference)
                .form(&form)
                .send()
                .await
                .map_err(|e| format!("stripe: {e}"))?;
            let st = r.status();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            if !st.is_success() {
                return Err(format!("stripe: {st} {}", v["error"]["message"]));
            }
            Ok(Invoice {
                external_id: v["id"]
                    .as_str()
                    .ok_or("stripe returned no session id")?
                    .into(),
                checkout_url: v["url"].as_str().map(Into::into),
                expires_at: v["expires_at"].as_i64().unwrap_or(now() + 86400),
                ..Default::default()
            })
        })
    }

    fn status<'a>(
        &'a self,
        external_id: &'a str,
        _kind: Kind,
        _amount: i64,
    ) -> BoxFut<'a, PayStatus> {
        Box::pin(async move {
            let v: Value = self
                .http
                .get(format!("{API}/checkout/sessions/{external_id}"))
                .bearer_auth(&self.key)
                .send()
                .await
                .map_err(|e| format!("stripe: {e}"))?
                .json()
                .await
                .map_err(|e| format!("stripe: {e}"))?;
            Ok(match (v["status"].as_str(), v["payment_status"].as_str()) {
                (_, Some("paid" | "no_payment_required")) => PayStatus::Paid,
                (Some("expired"), _) => PayStatus::Expired,
                _ => PayStatus::Pending,
            })
        })
    }

    fn parse_webhook<'a>(
        &'a self,
        headers: &'a HeaderMap,
        body: &'a [u8],
    ) -> BoxFut<'a, Option<WebhookEvent>> {
        Box::pin(async move {
            let secret = self
                .webhook_secret
                .as_deref()
                .ok_or("STRIPE_WEBHOOK_SECRET not set")?;
            let sig = headers
                .get("stripe-signature")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            verify_signature(secret, sig, body, now())?;
            let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
            let obj = &v["data"]["object"];
            let status = match (v["type"].as_str(), obj["payment_status"].as_str()) {
                (Some("checkout.session.completed"), Some("paid" | "no_payment_required")) => {
                    PayStatus::Paid
                }
                (Some("checkout.session.async_payment_succeeded"), _) => PayStatus::Paid,
                (Some("checkout.session.async_payment_failed" | "checkout.session.expired"), _) => {
                    PayStatus::Expired
                }
                _ => return Ok(None),
            };
            Ok(Some(WebhookEvent {
                provider: "stripe".into(),
                event_id: v["id"].as_str().unwrap_or_default().into(),
                external_tx_id: obj["id"].as_str().unwrap_or_default().into(),
                status,
                amount_minor: obj["amount_total"].as_i64(),
                currency: obj["currency"].as_str().map(|c| c.to_ascii_uppercase()),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stripe_signature() {
        let body = br#"{"id":"evt_1"}"#;
        let mut m = Hmac::<Sha256>::new_from_slice(b"whsec_test").unwrap();
        m.update(b"1700000000.");
        m.update(body);
        let sig = hex::encode(m.finalize().into_bytes());
        let h = format!("t=1700000000,v1=deadbeef,v1={sig}");
        assert!(verify_signature("whsec_test", &h, body, 1700000100).is_ok());
        assert!(
            verify_signature("whsec_test", &h, body, 1700001000).is_err(),
            "replay window"
        );
        assert!(verify_signature("whsec_other", &h, body, 1700000100).is_err());
    }
}
