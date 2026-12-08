//! LNbits wallet API with the wallet's *invoice/read* key (never the admin key:
//! this service only receives payments).

use super::{BillingProvider, BoxFut, Invoice, Kind, PayStatus, http_client};
use crate::config::Config;
use crate::db::now;
use serde_json::{Value, json};

pub struct LnBits {
    url: String,
    key: String,
    http: reqwest::Client,
}

impl LnBits {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        Ok(LnBits {
            url: cfg
                .lnbits_url
                .clone()
                .ok_or("PAYMENT_BACKEND=lnbits needs LNBITS_URL")?
                .trim_end_matches('/')
                .into(),
            key: cfg
                .lnbits_invoice_key
                .clone()
                .ok_or("PAYMENT_BACKEND=lnbits needs LNBITS_INVOICE_KEY")?,
            http: http_client(None),
        })
    }
}

impl BillingProvider for LnBits {
    fn name(&self) -> &'static str {
        "lnbits"
    }

    fn create_invoice<'a>(
        &'a self,
        amount_msat: u64,
        memo: &'a str,
        expiry_secs: u64,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let r = self
                .http
                .post(format!("{}/api/v1/payments", self.url))
                .header("X-Api-Key", &self.key)
                .json(&json!({"out": false, "amount": amount_msat.div_ceil(1000), "unit": "sat", "memo": memo, "expiry": expiry_secs}))
                .send()
                .await
                .map_err(|e| format!("lnbits: {e}"))?;
            let st = r.status();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            if !st.is_success() {
                return Err(format!("lnbits: {st} {v}"));
            }
            let hash = v["payment_hash"]
                .as_str()
                .ok_or("lnbits returned no payment_hash")?
                .to_string();
            Ok(Invoice {
                external_id: hash.clone(),
                bolt11: v["bolt11"]
                    .as_str()
                    .or(v["payment_request"].as_str())
                    .map(Into::into),
                payment_hash: Some(hash),
                expires_at: now() + expiry_secs as i64,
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
                .get(format!("{}/api/v1/payments/{external_id}", self.url))
                .header("X-Api-Key", &self.key)
                .send()
                .await
                .map_err(|e| format!("lnbits: {e}"))?
                .json()
                .await
                .map_err(|e| format!("lnbits: {e}"))?;
            Ok(if v["paid"].as_bool() == Some(true) {
                PayStatus::Paid
            } else {
                PayStatus::Pending
            })
        })
    }
}
