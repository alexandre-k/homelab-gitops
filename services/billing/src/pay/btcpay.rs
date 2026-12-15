//! BTCPay Server (Greenfield API), adapted from services/product-research.
//!
//! Invoices are priced in USD; BTCPay quotes BTC / sats / USDT at checkout time.
//! API key permissions: `btcpay.store.cancreateinvoice` + `btcpay.store.canviewinvoices`.
//! Webhook: POST {PUBLIC_URL}/api/v1/webhooks/btcpay, events InvoiceSettled,
//! InvoiceExpired, InvoiceInvalid and InvoicePaymentSettled (late payments),
//! secret = BTCPAY_WEBHOOK_SECRET.
//!
//! Privacy: BTCPay only ever sees our random payment id (`orderId`). No account id,
//! no email (buyer email collection is switched off per invoice).

use super::{Checkout, PayStatus, Webhook};
use crate::ids::ct_eq;
use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::time::Duration;

pub struct BtcPay {
    url: String,
    store: String,
    key: String,
    webhook_secret: Option<String>,
    http: reqwest::Client,
}

/// `https://btcpay.example.com` (a bare host name gets `https://`; plain `http://` is
/// accepted only for hosts inside the cluster / LAN, never on the public internet).
pub fn validate_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let with_scheme = with_scheme.trim_end_matches('/').to_string();
    let u = reqwest::Url::parse(&with_scheme)
        .map_err(|e| format!("BTCPAY_URL {raw:?} is not a valid URL ({e})"))?;
    match u.scheme() {
        "https" => {}
        "http" => eprintln!("warning: BTCPAY_URL uses plain http"),
        s => return Err(format!("BTCPAY_URL must start with https:// (got {s}://)")),
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err(format!("BTCPAY_URL {raw:?} has no host name"));
    }
    if u.query().is_some() || u.path().contains("/api/") {
        return Err("BTCPAY_URL must be the server root, e.g. https://btcpay.example.com".into());
    }
    Ok(with_scheme)
}

pub fn cents_to_decimal(c: i64) -> String {
    format!("{}.{:02}", c / 100, c % 100)
}

impl BtcPay {
    pub fn new(cfg: &crate::config::Config) -> Result<Self, String> {
        let url = validate_url(
            cfg.btcpay_url
                .as_deref()
                .ok_or("PAYMENT_BACKEND=btcpay needs BTCPAY_URL")?,
        )?;
        let store = cfg
            .btcpay_store_id
            .clone()
            .ok_or("PAYMENT_BACKEND=btcpay needs BTCPAY_STORE_ID")?;
        if !store.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("BTCPAY_STORE_ID must be the store id only (letters and digits, from the store settings URL)".into());
        }
        let key = cfg
            .btcpay_api_key
            .clone()
            .ok_or("PAYMENT_BACKEND=btcpay needs BTCPAY_API_KEY")?;
        if !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(
                "BTCPAY_API_KEY contains spaces, line breaks or non-ASCII characters (re-paste it)"
                    .into(),
            );
        }
        Ok(BtcPay {
            url,
            store,
            key,
            webhook_secret: cfg.btcpay_webhook_secret.clone(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .connect_timeout(Duration::from_secs(5))
                .user_agent("billing")
                .build()
                .map_err(|e| e.to_string())?,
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
        let r = r.send().await.map_err(|e| {
            let mut msg = format!("btcpay: {e}");
            let mut src = std::error::Error::source(&e);
            while let Some(c) = src {
                msg.push_str(&format!(": {c}"));
                src = c.source();
            }
            msg
        })?;
        let st = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !st.is_success() {
            return Err(format!("btcpay {path}: {st} {v}"));
        }
        Ok(v)
    }

    pub async fn create(
        &self,
        reference: &str,
        usd_cents: i64,
        redirect: &str,
    ) -> Result<Checkout, String> {
        let inv = self
            .req(
                reqwest::Method::POST,
                "/invoices",
                Some(json!({
                    "amount": cents_to_decimal(usd_cents),
                    "currency": "USD",
                    "metadata": {"orderId": reference, "itemDesc": "Account credit"},
                    "checkout": {
                        "expirationMinutes": 60,
                        "redirectURL": redirect,
                        "redirectAutomatically": true,
                        "requiresRefundEmail": false
                    }
                })),
            )
            .await?;
        Ok(Checkout {
            external_id: inv["id"]
                .as_str()
                .ok_or("btcpay returned no invoice id")?
                .into(),
            checkout_url: inv["checkoutLink"]
                .as_str()
                .ok_or("btcpay returned no checkoutLink")?
                .into(),
            expires_at: inv["expirationTime"]
                .as_i64()
                .unwrap_or(crate::now() + 3600),
        })
    }

    pub async fn status(&self, external_id: &str) -> Result<PayStatus, String> {
        if !external_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("bad invoice id".into());
        }
        let v = self
            .req(
                reqwest::Method::GET,
                &format!("/invoices/{external_id}"),
                None,
            )
            .await?;
        let st = parse_status(&v);
        if st != PayStatus::PaidLate {
            return Ok(st);
        }
        // Paid in full after expiry. BTCPay flags this as soon as the transaction is
        // seen, so only credit once every payment on it has met the store's settlement
        // rule (confirmations); until then keep asking.
        let pm = self
            .req(
                reqwest::Method::GET,
                &format!("/invoices/{external_id}/payment-methods"),
                None,
            )
            .await?;
        Ok(late_payment_status(&pm))
    }

    pub fn verify_webhook(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Option<Webhook>, String> {
        let secret = self
            .webhook_secret
            .as_deref()
            .ok_or("BTCPAY_WEBHOOK_SECRET not set")?;
        verify_webhook(secret, headers, body)
    }
}

/// Map a Greenfield invoice to our status. `PaidLate` here means "paid in full after
/// expiry, settlement not yet checked"; `status()` resolves it.
pub fn parse_status(v: &Value) -> PayStatus {
    match (v["status"].as_str(), v["additionalStatus"].as_str()) {
        (Some("Settled"), _) => PayStatus::Paid,
        (Some("Processing"), _) => PayStatus::Processing,
        (Some("Expired"), Some("PaidLate")) => PayStatus::PaidLate,
        (Some("Expired" | "Invalid"), _) => PayStatus::Expired,
        _ => PayStatus::Pending,
    }
}

/// For a late, fully paid invoice: Paid once every valid payment is Settled, Processing
/// while any valid payment is still confirming, Expired if every recorded attempt turned
/// out Invalid (double spend, dropped).
pub fn late_payment_status(methods: &Value) -> PayStatus {
    let payments: Vec<&Value> = methods
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|m| m["payments"].as_array().into_iter().flatten())
        .collect();
    if payments.is_empty() {
        return PayStatus::Processing;
    }
    let valid: Vec<&&Value> = payments
        .iter()
        .filter(|p| p["status"] != "Invalid")
        .collect();
    if valid.is_empty() {
        return PayStatus::Expired;
    }
    if valid.iter().all(|p| p["status"] == "Settled") {
        PayStatus::Paid
    } else {
        PayStatus::Processing
    }
}

pub fn verify_webhook(
    secret: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<Webhook>, String> {
    let sig = headers
        .get("btcpay-sig")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let got = hex::decode(sig.trim_start_matches("sha256=")).map_err(|_| "bad BTCPay-Sig")?;
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|e| e.to_string())?;
    m.update(body);
    if !ct_eq(&m.finalize().into_bytes(), &got) {
        return Err("BTCPay-Sig mismatch".into());
    }
    let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if !matches!(
        v["type"].as_str(),
        Some("InvoiceSettled" | "InvoiceExpired" | "InvoiceInvalid" | "InvoicePaymentSettled")
    ) {
        return Ok(None);
    }
    Ok(Some(Webhook {
        event_id: v["deliveryId"].as_str().unwrap_or_default().into(),
        external_id: v["invoiceId"].as_str().unwrap_or_default().into(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(
            validate_url("testnet.demo.btcpayserver.org").unwrap(),
            "https://testnet.demo.btcpayserver.org"
        );
        assert_eq!(
            validate_url(" https://pay.example.com/ ").unwrap(),
            "https://pay.example.com"
        );
        assert!(validate_url("ftp://x.example").is_err());
        assert!(validate_url("https://").is_err());
        assert!(validate_url("https://x.example/api/v1/stores").is_err());
    }

    #[test]
    fn decimals() {
        assert_eq!(cents_to_decimal(500), "5.00");
        assert_eq!(cents_to_decimal(1234), "12.34");
        assert_eq!(cents_to_decimal(7), "0.07");
    }

    #[test]
    fn webhook_signature() {
        let body = br#"{"type":"InvoiceSettled","deliveryId":"d1","invoiceId":"inv1"}"#;
        let mut m = Hmac::<Sha256>::new_from_slice(b"s3cret").unwrap();
        m.update(body);
        let mut h = HeaderMap::new();
        h.insert(
            "btcpay-sig",
            format!("sha256={}", hex::encode(m.finalize().into_bytes()))
                .parse()
                .unwrap(),
        );
        let w = verify_webhook("s3cret", &h, body).unwrap().unwrap();
        assert_eq!(w.external_id, "inv1");
        assert!(verify_webhook("other", &h, body).is_err());
        assert!(verify_webhook("s3cret", &h, b"{}").is_err());
    }

    #[test]
    fn statuses() {
        assert_eq!(parse_status(&json!({"status": "Settled"})), PayStatus::Paid);
        assert_eq!(
            parse_status(&json!({"status": "Processing"})),
            PayStatus::Processing
        );
        assert_eq!(parse_status(&json!({"status": "New"})), PayStatus::Pending);
        assert_eq!(
            parse_status(&json!({"status": "Expired"})),
            PayStatus::Expired
        );
        assert_eq!(
            parse_status(&json!({"status": "Expired", "additionalStatus": "PaidPartial"})),
            PayStatus::Expired
        );
        assert_eq!(
            parse_status(&json!({"status": "Expired", "additionalStatus": "PaidLate"})),
            PayStatus::PaidLate
        );
    }

    #[test]
    fn late_payments() {
        let pm = |a: &str, b: &str| {
            json!([{"paymentMethodId": "BTC-CHAIN", "payments": [{"status": a}]},
                   {"paymentMethodId": "BTC-LN", "payments": [{"status": b}]}])
        };
        assert_eq!(
            late_payment_status(&pm("Settled", "Settled")),
            PayStatus::Paid
        );
        assert_eq!(
            late_payment_status(&pm("Processing", "Settled")),
            PayStatus::Processing
        );
        assert_eq!(
            late_payment_status(&pm("Invalid", "Invalid")),
            PayStatus::Expired
        );
        // Replaced/RBF invalid attempt alongside a settled replacement payment on the
        // same PaidLate invoice still settles once all valid attempts are Settled.
        assert_eq!(
            late_payment_status(&json!([
                {"paymentMethodId": "BTC-CHAIN", "payments": [{"status": "Invalid"}, {"status": "Settled"}]},
                {"paymentMethodId": "BTC-LN", "payments": []},
                {"paymentMethodId": "USDt-POLYGON", "payments": []}
            ])),
            PayStatus::Paid
        );
        assert_eq!(
            late_payment_status(&json!([
                {"paymentMethodId": "BTC-CHAIN", "payments": [{"status": "Invalid"}]},
                {"paymentMethodId": "USDt-POLYGON", "payments": [{"status": "Processing"}]}
            ])),
            PayStatus::Processing
        );
        assert_eq!(late_payment_status(&json!([])), PayStatus::Processing);
        assert_eq!(late_payment_status(&Value::Null), PayStatus::Processing);
    }
}
