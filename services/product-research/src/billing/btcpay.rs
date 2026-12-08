//! BTCPay Server Greenfield API: one invoice offers Lightning and on-chain.
//! API key permissions: btcpay.store.cancreateinvoice + btcpay.store.canviewinvoices.
//! Webhook (optional, recommended): POST /api/v1/billing/webhooks/btcpay, secret in
//! BTCPAY_WEBHOOK_SECRET, events InvoiceSettled / InvoiceExpired / InvoiceInvalid.

use super::{BillingProvider, BoxFut, Invoice, Kind, PayStatus, WebhookEvent, http_client};
use crate::billing::l402::ct_eq;
use crate::config::Config;
use crate::db::{now, random_id};
use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

pub struct BtcPay {
    url: String,
    store: String,
    key: String,
    webhook_secret: Option<String>,
    http: reqwest::Client,
}

impl BtcPay {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        Ok(BtcPay {
            url: cfg
                .btcpay_url
                .clone()
                .ok_or("PAYMENT_BACKEND=btcpay needs BTCPAY_URL")?
                .trim_end_matches('/')
                .into(),
            store: cfg
                .btcpay_store_id
                .clone()
                .ok_or("PAYMENT_BACKEND=btcpay needs BTCPAY_STORE_ID")?,
            key: cfg
                .btcpay_api_key
                .clone()
                .ok_or("PAYMENT_BACKEND=btcpay needs BTCPAY_API_KEY")?,
            webhook_secret: cfg.btcpay_webhook_secret.clone(),
            http: http_client(None),
        })
    }

    async fn req(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let mut r = self
            .http
            .request(
                method,
                format!("{}/api/v1/stores/{}{path}", self.url, self.store),
            )
            .header("Authorization", format!("token {}", self.key));
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.map_err(|e| format!("btcpay: {e}"))?;
        let st = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !st.is_success() {
            return Err(format!("btcpay {path}: {st} {v}"));
        }
        Ok(v)
    }

    async fn invoice(
        &self,
        amount_sat: u64,
        memo: &str,
        minutes: u64,
    ) -> Result<(Value, Vec<Value>), String> {
        let inv = self
            .req(
                reqwest::Method::POST,
                "/invoices",
                Some(json!({
                    "amount": amount_sat.to_string(),
                    "currency": "SATS",
                    "metadata": {"orderId": random_id("pr-"), "itemDesc": memo},
                    "checkout": {"expirationMinutes": minutes.max(1)}
                })),
            )
            .await?;
        let id = inv["id"].as_str().ok_or("btcpay returned no invoice id")?;
        let methods = self
            .req(
                reqwest::Method::GET,
                &format!("/invoices/{id}/payment-methods"),
                None,
            )
            .await?
            .as_array()
            .cloned()
            .unwrap_or_default();
        Ok((inv, methods))
    }
}

fn method_id(m: &Value) -> String {
    m["paymentMethodId"]
        .as_str()
        .or(m["paymentMethod"].as_str())
        .unwrap_or("")
        .to_ascii_uppercase()
}
fn is_ln(id: &str) -> bool {
    id.contains("LN") || id.contains("LIGHTNING")
}

impl BillingProvider for BtcPay {
    fn name(&self) -> &'static str {
        "btcpay"
    }

    fn create_invoice<'a>(
        &'a self,
        amount_msat: u64,
        memo: &'a str,
        expiry_secs: u64,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let (inv, methods) = self
                .invoice(amount_msat.div_ceil(1000), memo, expiry_secs.div_ceil(60))
                .await?;
            let ln = methods
                .iter()
                .find(|m| is_ln(&method_id(m)))
                .ok_or("BTCPay store has no Lightning payment method enabled")?;
            let bolt11 = ln["destination"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches("lightning:")
                .to_string();
            Ok(Invoice {
                external_id: inv["id"].as_str().unwrap_or("").into(),
                bolt11: Some(bolt11),
                checkout_url: inv["checkoutLink"].as_str().map(Into::into),
                expires_at: inv["expirationTime"]
                    .as_i64()
                    .unwrap_or(now() + expiry_secs as i64),
                ..Default::default()
            })
        })
    }

    fn create_onchain<'a>(&'a self, amount_sat: u64, memo: &'a str) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let (inv, methods) = self.invoice(amount_sat, memo, 24 * 60).await?;
            let chain = methods.iter().find(|m| {
                let id = method_id(m);
                !is_ln(&id) && id.starts_with("BTC")
            });
            Ok(Invoice {
                external_id: inv["id"].as_str().unwrap_or("").into(),
                address: chain
                    .and_then(|m| m["destination"].as_str())
                    .map(Into::into),
                checkout_url: inv["checkoutLink"].as_str().map(Into::into),
                expires_at: inv["expirationTime"].as_i64().unwrap_or(now() + 86400),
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
            let v = self
                .req(
                    reqwest::Method::GET,
                    &format!("/invoices/{external_id}"),
                    None,
                )
                .await?;
            Ok(match v["status"].as_str() {
                Some("Settled") => PayStatus::Paid,
                Some("Expired" | "Invalid") => PayStatus::Expired,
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
                .ok_or("BTCPAY_WEBHOOK_SECRET not set")?;
            let sig = headers
                .get("btcpay-sig")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let got =
                hex::decode(sig.trim_start_matches("sha256=")).map_err(|_| "bad BTCPay-Sig")?;
            let mut m =
                Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|e| e.to_string())?;
            m.update(body);
            if !ct_eq(&m.finalize().into_bytes(), &got) {
                return Err("BTCPay-Sig mismatch".into());
            }
            let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
            let status = match v["type"].as_str() {
                Some("InvoiceSettled") => PayStatus::Paid,
                Some("InvoiceExpired" | "InvoiceInvalid") => PayStatus::Expired,
                _ => return Ok(None),
            };
            Ok(Some(WebhookEvent {
                provider: "btcpay".into(),
                event_id: v["deliveryId"].as_str().unwrap_or_default().into(),
                external_tx_id: v["invoiceId"].as_str().unwrap_or_default().into(),
                status,
                amount_minor: None,
                currency: None,
            }))
        })
    }
}
