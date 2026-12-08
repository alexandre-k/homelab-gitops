//! Core Lightning via clnrest (CLN >= 23.08): `POST /v1/<method>` with a `Rune` header.
//! Create the rune with only what is needed:
//!   lightning-cli createrune restrictions='[["method=invoice","method=listinvoices","method=newaddr","method=listfunds"]]'

use super::{BillingProvider, BoxFut, Invoice, Kind, PayStatus, http_client};
use crate::config::Config;
use crate::db::{now, random_id};
use serde_json::{Value, json};

pub struct Cln {
    url: String,
    rune: String,
    http: reqwest::Client,
}

impl Cln {
    pub fn new(cfg: &Config) -> Result<Self, String> {
        Ok(Cln {
            url: cfg
                .cln_rest_url
                .clone()
                .ok_or("PAYMENT_BACKEND=cln needs CLN_REST_URL")?
                .trim_end_matches('/')
                .into(),
            rune: cfg
                .cln_rune
                .clone()
                .ok_or("PAYMENT_BACKEND=cln needs CLN_RUNE")?,
            http: http_client(cfg.cln_ca_cert.as_deref()),
        })
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let r = self
            .http
            .post(format!("{}/v1/{method}", self.url))
            .header("Rune", &self.rune)
            .json(&params)
            .send()
            .await
            .map_err(|e| format!("cln {method}: {e}"))?;
        let status = r.status();
        let v: Value = r.json().await.map_err(|e| format!("cln {method}: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "cln {method}: {status} {}",
                v.get("message").unwrap_or(&v)
            ));
        }
        Ok(v)
    }
}

/// clnrest returns msat as a number (new) or "1234msat" (old).
fn msat(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| {
            v.as_str()
                .and_then(|s| s.trim_end_matches("msat").parse().ok())
        })
        .unwrap_or(0)
}

impl BillingProvider for Cln {
    fn name(&self) -> &'static str {
        "cln"
    }

    fn create_invoice<'a>(
        &'a self,
        amount_msat: u64,
        memo: &'a str,
        expiry_secs: u64,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let label = random_id("pr-");
            let v = self
                .rpc("invoice", json!({"amount_msat": amount_msat, "label": label, "description": memo, "expiry": expiry_secs}))
                .await?;
            Ok(Invoice {
                external_id: label,
                bolt11: v["bolt11"].as_str().map(Into::into),
                payment_hash: v["payment_hash"].as_str().map(Into::into),
                expires_at: v["expires_at"]
                    .as_i64()
                    .unwrap_or(now() + expiry_secs as i64),
                ..Default::default()
            })
        })
    }

    fn create_onchain<'a>(&'a self, _amount_sat: u64, _memo: &'a str) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let v = self
                .rpc("newaddr", json!({"addresstype": "bech32"}))
                .await?;
            let addr = v["bech32"]
                .as_str()
                .ok_or("cln newaddr returned no address")?
                .to_string();
            Ok(Invoice {
                external_id: addr.clone(),
                address: Some(addr),
                expires_at: now() + 7 * 86400,
                ..Default::default()
            })
        })
    }

    fn status<'a>(
        &'a self,
        external_id: &'a str,
        kind: Kind,
        amount_minor: i64,
    ) -> BoxFut<'a, PayStatus> {
        Box::pin(async move {
            if kind == Kind::Onchain {
                // Confirmed outputs paying the fresh address (amount_minor is in sats).
                let v = self.rpc("listfunds", json!({})).await?;
                let got: u64 = v["outputs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|o| {
                        o["address"].as_str() == Some(external_id)
                            && o["status"].as_str() == Some("confirmed")
                    })
                    .map(|o| msat(&o["amount_msat"]))
                    .sum();
                return Ok(if got >= amount_minor as u64 * 1000 {
                    PayStatus::Paid
                } else {
                    PayStatus::Pending
                });
            }
            let v = self
                .rpc("listinvoices", json!({"label": external_id}))
                .await?;
            Ok(match v["invoices"][0]["status"].as_str() {
                Some("paid") => PayStatus::Paid,
                Some("expired") => PayStatus::Expired,
                _ => PayStatus::Pending,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn msat_formats() {
        assert_eq!(super::msat(&serde_json::json!(5000)), 5000);
        assert_eq!(super::msat(&serde_json::json!("5000msat")), 5000);
    }
}
