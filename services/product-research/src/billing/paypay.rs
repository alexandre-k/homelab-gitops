//! PayPay Open Payment API (dynamic QR, JPY). Behind ENABLE_PAYPAY=false by default.
//! PAYPAY_BASE_URL: https://stg-api.sandbox.paypay.ne.jp (sandbox) or
//! https://api.paypay.ne.jp (production).
//!
//! PayPay notifications carry no signature, so a webhook is only a hint: the payment
//! status is always re-read from the API (HMAC-authenticated) before crediting.

use super::{BillingProvider, BoxFut, Invoice, Kind, PayStatus, WebhookEvent, http_client};
use crate::config::Config;
use crate::db::{now, random_bytes};
use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use md5::{Digest, Md5};
use serde_json::{Value, json};
use sha2::Sha256;

pub struct PayPay {
    base: String,
    key: String,
    secret: String,
    merchant: String,
    redirect: String,
    http: reqwest::Client,
}

/// `Authorization: hmac OPA-Auth:<key>:<mac>:<nonce>:<epoch>:<hash>` (PayPay OPA spec).
pub fn auth_header(
    key: &str,
    secret: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
    nonce: &str,
    epoch: i64,
) -> String {
    let (content_type, hash) = match body {
        Some(b) => {
            let ct = "application/json";
            let mut h = Md5::new();
            h.update(ct.as_bytes());
            h.update(b.as_bytes());
            (ct.to_string(), STANDARD.encode(h.finalize()))
        }
        None => ("empty".to_string(), "empty".to_string()),
    };
    let data = [
        path,
        method,
        nonce,
        &epoch.to_string(),
        &content_type,
        &hash,
    ]
    .join("\n");
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    m.update(data.as_bytes());
    let mac = STANDARD.encode(m.finalize().into_bytes());
    format!("hmac OPA-Auth:{key}:{mac}:{nonce}:{epoch}:{hash}")
}

impl PayPay {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        Ok(PayPay {
            base: cfg.paypay_base_url.trim_end_matches('/').into(),
            key: cfg
                .paypay_api_key
                .clone()
                .ok_or("ENABLE_PAYPAY=true needs PAYPAY_API_KEY")?,
            secret: cfg
                .paypay_api_secret
                .clone()
                .ok_or("ENABLE_PAYPAY=true needs PAYPAY_API_SECRET")?,
            merchant: cfg
                .paypay_merchant_id
                .clone()
                .ok_or("ENABLE_PAYPAY=true needs PAYPAY_MERCHANT_ID")?,
            redirect: cfg.public_base_url.trim_end_matches('/').to_string(),
            http: http_client(None),
        })
    }

    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let body_s = body.as_ref().map(|b| b.to_string());
        let nonce = hex::encode(random_bytes::<4>());
        let auth = auth_header(
            &self.key,
            &self.secret,
            method.as_str(),
            path,
            body_s.as_deref(),
            &nonce,
            now(),
        );
        let mut r = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("Authorization", auth)
            .header("X-ASSUME-MERCHANT", &self.merchant);
        if let Some(b) = body_s {
            r = r.header("Content-Type", "application/json").body(b);
        }
        let v: Value = r
            .send()
            .await
            .map_err(|e| format!("paypay: {e}"))?
            .json()
            .await
            .map_err(|e| format!("paypay: {e}"))?;
        if v["resultInfo"]["code"].as_str() != Some("SUCCESS") {
            return Err(format!("paypay {path}: {}", v["resultInfo"]));
        }
        Ok(v["data"].clone())
    }
}

impl BillingProvider for PayPay {
    fn name(&self) -> &'static str {
        "paypay"
    }

    fn create_checkout<'a>(
        &'a self,
        amount_minor: i64,
        _currency: &'a str,
        reference: &'a str,
        memo: &'a str,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let d = self
                .call(
                    reqwest::Method::POST,
                    "/v2/codes",
                    Some(json!({
                        "merchantPaymentId": reference,
                        "amount": {"amount": amount_minor, "currency": "JPY"},
                        "codeType": "ORDER_QR",
                        "orderDescription": memo,
                        "isAuthorization": false,
                        "redirectUrl": format!("{}/api/v1/billing/payments/{reference}", self.redirect),
                        "redirectType": "WEB_LINK",
                        "requestedAt": now(),
                    })),
                )
                .await?;
            Ok(Invoice {
                external_id: reference.into(),
                checkout_url: d["url"].as_str().map(Into::into),
                expires_at: d["expiryDate"].as_i64().unwrap_or(now() + 300),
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
            let d = self
                .call(
                    reqwest::Method::GET,
                    &format!("/v2/codes/payments/{external_id}"),
                    None,
                )
                .await?;
            Ok(match d["status"].as_str() {
                Some("COMPLETED") => PayStatus::Paid,
                Some("EXPIRED" | "FAILED" | "CANCELED") => PayStatus::Expired,
                _ => PayStatus::Pending,
            })
        })
    }

    fn parse_webhook<'a>(
        &'a self,
        _headers: &'a HeaderMap,
        body: &'a [u8],
    ) -> BoxFut<'a, Option<WebhookEvent>> {
        Box::pin(async move {
            let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
            let Some(mpid) = v["merchant_order_id"]
                .as_str()
                .or(v["merchantPaymentId"].as_str())
            else {
                return Ok(None);
            };
            // Unsigned notification: trust only what the API says.
            let status = self.status(mpid, Kind::Checkout, 0).await?;
            if status == PayStatus::Pending {
                return Ok(None);
            }
            Ok(Some(WebhookEvent {
                provider: "paypay".into(),
                event_id: format!("{mpid}:{}", v["state"].as_str().unwrap_or("?")),
                external_tx_id: mpid.into(),
                status,
                amount_minor: v["order_amount"].as_i64(),
                currency: Some("JPY".into()),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn opa_auth_shape() {
        let h = super::auth_header(
            "k",
            "s",
            "GET",
            "/v2/codes/payments/x",
            None,
            "abcd1234",
            1700000000,
        );
        assert!(h.starts_with("hmac OPA-Auth:k:"));
        assert!(h.ends_with(":abcd1234:1700000000:empty"));
        let p = super::auth_header("k", "s", "POST", "/v2/codes", Some("{}"), "n", 1);
        assert!(!p.ends_with(":empty"));
    }
}
