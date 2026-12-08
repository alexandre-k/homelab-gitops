//! Billing: the `BillingProvider` trait, the provider-agnostic `WebhookEvent`, and
//! the `Billing` service that ties providers to the SQLite ledger (crate::db).
//!
//! Phase 1 (live): Lightning / on-chain through Core Lightning (CLN REST), BTCPay
//! Server (Greenfield) or LNbits, selected by PAYMENT_BACKEND; L402 pay-per-call.
//! Phase 2 (behind ENABLE_STRIPE / ENABLE_PAYPAY): Stripe Checkout and PayPay OPA.
//! Every provider produces the same `PaymentIntent` rows and `WebhookEvent`s, so a
//! new provider is one adapter file: no schema or API change.

pub mod btcpay;
pub mod cln;
pub mod fake;
pub mod l402;
pub mod lnbits;
pub mod paypay;
pub mod stripe;

use crate::config::Config;
use crate::db::{Db, PaymentIntent, Price, now, random_id};
use axum::http::HeaderMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// What a provider returns when asked for money.
#[derive(Debug, Clone, Default)]
pub struct Invoice {
    /// Provider-side id used for status lookups (CLN label, BTCPay invoice id, LNbits
    /// payment hash, Stripe session id, PayPay merchantPaymentId).
    pub external_id: String,
    pub bolt11: Option<String>,
    pub payment_hash: Option<String>,
    pub checkout_url: Option<String>,
    pub address: Option<String>,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayStatus {
    Pending,
    Paid,
    Expired,
}

/// Normalized webhook from any provider.
#[derive(Debug, Clone, PartialEq)]
pub struct WebhookEvent {
    /// "lightning" | "bitcoin" | "stripe" | "paypay"
    pub provider: String,
    /// Provider's delivery/event id; (provider, event_id) is processed at most once.
    pub event_id: String,
    /// Matches payment_intents.external_tx_id.
    pub external_tx_id: String,
    pub status: PayStatus,
    pub amount_minor: Option<i64>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Lightning,
    Onchain,
    Checkout,
}

/// A payment backend. Implement the methods the backend supports; the defaults
/// report "unsupported" so callers can fall back cleanly.
pub trait BillingProvider: Send + Sync {
    /// Backend id stored in payment_intents.backend (cln, btcpay, lnbits, stripe, ...).
    fn name(&self) -> &'static str;

    fn create_invoice<'a>(
        &'a self,
        _amount_msat: u64,
        _memo: &'a str,
        _expiry_secs: u64,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async { Err("Lightning invoices are not supported by this backend".to_string()) })
    }
    fn create_onchain<'a>(&'a self, _amount_sat: u64, _memo: &'a str) -> BoxFut<'a, Invoice> {
        Box::pin(async { Err("on-chain payments are not supported by this backend".to_string()) })
    }
    /// Fiat checkout (Stripe / PayPay). `reference` is our intent id.
    fn create_checkout<'a>(
        &'a self,
        _amount_minor: i64,
        _currency: &'a str,
        _reference: &'a str,
        _memo: &'a str,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async { Err("checkout is not supported by this backend".to_string()) })
    }
    fn status<'a>(
        &'a self,
        external_id: &'a str,
        kind: Kind,
        amount_minor: i64,
    ) -> BoxFut<'a, PayStatus>;
    /// Verify + normalize a webhook. Ok(None) = valid but irrelevant event.
    fn parse_webhook<'a>(
        &'a self,
        _headers: &'a HeaderMap,
        _body: &'a [u8],
    ) -> BoxFut<'a, Option<WebhookEvent>> {
        Box::pin(async { Err("webhooks are not supported by this backend".to_string()) })
    }
}

pub fn http_client(extra_root_pem: Option<&str>) -> reqwest::Client {
    let mut b = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(1)
        .user_agent(concat!("product-research/", env!("CARGO_PKG_VERSION")));
    if let Some(pem) = extra_root_pem {
        match reqwest::Certificate::from_pem(pem.as_bytes()) {
            Ok(c) => b = b.add_root_certificate(c),
            Err(e) => eprintln!("warn: ignoring invalid CA certificate: {e}"),
        }
    }
    b.build().expect("http client")
}

/// Pricing math shared by API, MCP and UI (credit estimate shown before a run).
pub fn estimate_tokens(endpoint: &str, depth: &str, items: usize) -> i64 {
    match endpoint {
        "compare" => 4000 + 3000 * items.max(2) as i64,
        _ => match depth {
            "quick" => 6000,
            "deep" => 24000,
            _ => 12000,
        },
    }
}
fn ceil_div(a: i64, b: i64) -> i64 {
    (a.max(0) + b - 1) / b
}
pub fn estimate_credits(p: &Price, tokens: i64) -> i64 {
    (p.base_credits + ceil_div(p.per_1k_tokens * tokens, 1000))
        .min(p.max_credits.max(p.base_credits))
}
pub fn actual_credits(p: &Price, total_tokens: i64) -> i64 {
    p.base_credits + ceil_div(p.per_1k_tokens * total_tokens.max(0), 1000)
}

pub struct Billing {
    pub cfg: Config,
    pub db: Db,
    pub ln: Option<Arc<dyn BillingProvider>>,
    pub stripe: Option<Arc<dyn BillingProvider>>,
    pub paypay: Option<Arc<dyn BillingProvider>>,
    /// Kept to let the admin UI simulate payments when PAYMENT_BACKEND=fake.
    pub fake: Option<Arc<fake::Fake>>,
}

pub struct Challenge {
    pub macaroon: l402::Macaroon,
    pub bolt11: String,
    pub credits: i64,
    pub amount_sat: u64,
    pub intent_id: String,
}

impl Billing {
    pub fn new(cfg: &Config, db: Db) -> Result<Self, String> {
        let mut fake_handle = None;
        let ln: Option<Arc<dyn BillingProvider>> = match cfg.payment_backend.as_str() {
            "cln" => Some(Arc::new(cln::Cln::new(cfg)?)),
            "btcpay" => Some(Arc::new(btcpay::BtcPay::new(cfg)?)),
            "lnbits" => Some(Arc::new(lnbits::LnBits::new(cfg)?)),
            "fake" => {
                let f = Arc::new(fake::Fake::default());
                fake_handle = Some(f.clone());
                Some(f)
            }
            _ => None,
        };
        let stripe: Option<Arc<dyn BillingProvider>> = if cfg.enable_stripe {
            Some(Arc::new(stripe::Stripe::new(cfg)?))
        } else {
            None
        };
        let paypay: Option<Arc<dyn BillingProvider>> = if cfg.enable_paypay {
            Some(Arc::new(paypay::PayPay::new(cfg)?))
        } else {
            None
        };
        Ok(Billing {
            cfg: cfg.clone(),
            db,
            ln,
            stripe,
            paypay,
            fake: fake_handle,
        })
    }

    fn master_key(&self) -> &[u8] {
        self.cfg.l402_root_key.as_deref().unwrap_or("").as_bytes()
    }

    pub fn credits_to_msat(&self, credits: i64) -> u64 {
        (credits.max(1) as u64).saturating_mul(self.cfg.msat_per_credit)
    }

    pub fn l402_available(&self) -> bool {
        self.cfg.l402_enabled && self.ln.is_some()
    }

    /// Mint a Lightning invoice + macaroon for one call of `endpoint` costing `credits`.
    pub async fn l402_challenge(&self, endpoint: &str, credits: i64) -> Result<Challenge, String> {
        let ln = self
            .ln
            .as_ref()
            .filter(|_| self.cfg.l402_enabled)
            .ok_or("L402 is disabled")?;
        let msat = self.credits_to_msat(credits);
        let inv = ln
            .create_invoice(
                msat,
                &format!("product-research {endpoint} (1 call)"),
                self.cfg.invoice_expiry_secs,
            )
            .await?;
        let bolt11 = inv.bolt11.clone().ok_or("backend returned no bolt11")?;
        let ph = match &inv.payment_hash {
            Some(h) => {
                <[u8; 32]>::try_from(hex::decode(h).map_err(|_| "bad payment hash")?.as_slice())
                    .map_err(|_| "bad payment hash length")?
            }
            None => l402::bolt11_payment_hash(&bolt11)?,
        };
        let expiry = now() + 86400; // the token stays usable for a day after payment
        let mac = l402::mint_token(self.master_key(), ph, endpoint, expiry);
        let intent = PaymentIntent {
            id: random_id("pi_"),
            provider: "lightning".into(),
            backend: ln.name().into(),
            external_tx_id: inv.external_id.clone(),
            purpose: "l402".into(),
            api_key_id: None,
            amount_minor: msat.div_ceil(1000) as i64,
            currency: "SAT".into(),
            credits_granted: credits,
            status: "pending".into(),
            payment_hash: Some(hex::encode(ph)),
            payment_request: Some(bolt11.clone()),
            checkout_url: inv.checkout_url.clone(),
            address: None,
            created_at: now(),
            expires_at: Some(inv.expires_at),
            settled_at: None,
        };
        let intent_id = intent.id.clone();
        self.db
            .insert_intent(intent)
            .await
            .map_err(|e| e.to_string())?;
        self.db
            .insert_l402(hex::encode(ph), intent_id.clone(), endpoint.into(), credits)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Challenge {
            macaroon: mac,
            bolt11,
            credits,
            amount_sat: msat.div_ceil(1000),
            intent_id,
        })
    }

    /// Verify an L402 Authorization header and consume the token (single use).
    /// Returns (payment_hash, credits paid).
    pub async fn redeem_l402(&self, header: &str, needed: i64) -> Result<(String, i64), String> {
        if !self.cfg.l402_enabled {
            return Err("L402 is disabled".into());
        }
        let v = l402::verify_header(self.master_key(), header, now())?;
        let (endpoint, credits) = self
            .db
            .consume_l402(v.payment_hash.clone())
            .await
            .map_err(|e| e.to_string())?
            .ok_or("L402 token unknown or already used")?;
        if endpoint != v.endpoint || credits < needed {
            // Not burned: the payer can still use it for a call it does cover.
            let _ = self.db.restore_l402(v.payment_hash.clone()).await;
            return Err(format!(
                "this token paid {credits} credits for '{endpoint}'; this call needs {needed} for '{}'",
                v.endpoint
            ));
        }
        Ok((v.payment_hash, credits))
    }

    /// Lightning / on-chain / fiat top-up for an API key.
    pub async fn create_topup(
        &self,
        key_id: &str,
        method: &str,
        amount: i64,
    ) -> Result<PaymentIntent, String> {
        if amount <= 0 {
            return Err("amount must be positive".into());
        }
        let id = random_id("pi_");
        let (provider, backend, inv, amount_minor, currency, credits) = match method {
            "lightning" | "onchain" | "bitcoin" => {
                let ln = self
                    .ln
                    .as_ref()
                    .ok_or("no crypto PAYMENT_BACKEND configured")?;
                let credits = amount; // amount is in credits
                let msat = self.credits_to_msat(credits);
                let memo = format!("product-research top-up {credits} credits");
                let inv = if method == "lightning" {
                    ln.create_invoice(msat, &memo, self.cfg.invoice_expiry_secs)
                        .await?
                } else {
                    ln.create_onchain(msat.div_ceil(1000), &memo).await?
                };
                let provider = if method == "lightning" {
                    "lightning"
                } else {
                    "bitcoin"
                };
                (
                    provider,
                    ln.name(),
                    inv,
                    msat.div_ceil(1000) as i64,
                    "SAT".to_string(),
                    credits,
                )
            }
            "stripe" => {
                let p = self
                    .stripe
                    .as_ref()
                    .ok_or("Stripe is disabled (ENABLE_STRIPE=false)")?;
                let credits = amount * self.cfg.stripe_credits_per_minor as i64;
                let cur = self.cfg.stripe_currency.clone();
                let inv = p
                    .create_checkout(amount, &cur, &id, &format!("{credits} research credits"))
                    .await?;
                (
                    "stripe",
                    p.name(),
                    inv,
                    amount,
                    cur.to_ascii_uppercase(),
                    credits,
                )
            }
            "paypay" => {
                let p = self
                    .paypay
                    .as_ref()
                    .ok_or("PayPay is disabled (ENABLE_PAYPAY=false)")?;
                let credits = amount * self.cfg.paypay_credits_per_jpy as i64;
                let inv = p
                    .create_checkout(amount, "JPY", &id, &format!("{credits} research credits"))
                    .await?;
                ("paypay", p.name(), inv, amount, "JPY".to_string(), credits)
            }
            m => {
                return Err(format!(
                    "unknown method {m}: lightning | onchain | stripe | paypay"
                ));
            }
        };
        let intent = PaymentIntent {
            id,
            provider: provider.into(),
            backend: backend.into(),
            external_tx_id: inv.external_id,
            purpose: "topup".into(),
            api_key_id: Some(key_id.into()),
            amount_minor,
            currency,
            credits_granted: credits,
            status: "pending".into(),
            payment_hash: inv.payment_hash.or_else(|| {
                inv.bolt11
                    .as_deref()
                    .and_then(|b| l402::bolt11_payment_hash(b).ok())
                    .map(hex::encode)
            }),
            payment_request: inv.bolt11,
            checkout_url: inv.checkout_url,
            address: inv.address,
            created_at: now(),
            expires_at: Some(inv.expires_at),
            settled_at: None,
        };
        self.db
            .insert_intent(intent.clone())
            .await
            .map_err(|e| e.to_string())?;
        Ok(intent)
    }

    fn provider_for(&self, backend: &str) -> Option<&Arc<dyn BillingProvider>> {
        [&self.ln, &self.stripe, &self.paypay]
            .into_iter()
            .flatten()
            .find(|p| p.name() == backend)
    }

    /// Ask the backend about a pending intent; settle it (idempotently) if paid.
    pub async fn refresh_intent(&self, id: &str) -> Result<PaymentIntent, String> {
        let p = self
            .db
            .get_intent(id.into())
            .await
            .map_err(|e| e.to_string())?
            .ok_or("unknown payment")?;
        if p.status != "pending" {
            return Ok(p);
        }
        if let Some(prov) = self.provider_for(&p.backend) {
            let kind = match p.provider.as_str() {
                "lightning" => Kind::Lightning,
                "bitcoin" => Kind::Onchain,
                _ => Kind::Checkout,
            };
            // external_tx_id is the CLN label / on-chain address, BTCPay invoice id,
            // LNbits payment hash, Stripe session id or PayPay merchantPaymentId.
            match prov.status(&p.external_tx_id, kind, p.amount_minor).await? {
                PayStatus::Paid if p.purpose == "topup" => {
                    self.db
                        .settle_intent(p.id.clone())
                        .await
                        .map_err(|e| e.to_string())?;
                }
                PayStatus::Expired => {
                    self.db
                        .expire_intent(p.id.clone())
                        .await
                        .map_err(|e| e.to_string())?;
                }
                _ => {}
            }
        }
        self.db
            .get_intent(id.into())
            .await
            .map_err(|e| e.to_string())?
            .ok_or("unknown payment".into())
    }

    /// Verified, idempotent webhook processing for any provider.
    pub async fn handle_webhook(
        &self,
        backend: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<&'static str, String> {
        let prov = self.provider_for(backend).ok_or("provider disabled")?;
        let Some(ev) = prov.parse_webhook(headers, body).await? else {
            return Ok("ignored");
        };
        let Some(intent) = self
            .db
            .find_intent(backend.into(), ev.external_tx_id.clone())
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok("unknown intent");
        };
        match ev.status {
            PayStatus::Paid => {
                if let Some(a) = ev.amount_minor
                    && a < intent.amount_minor
                {
                    return Err(format!("paid {a} < expected {}", intent.amount_minor));
                }
                if intent.purpose == "topup" {
                    self.db
                        .settle_intent(intent.id)
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            PayStatus::Expired => self
                .db
                .expire_intent(intent.id)
                .await
                .map_err(|e| e.to_string())?,
            PayStatus::Pending => {}
        }
        // Recorded after success so a failed attempt is retried by the provider.
        self.db
            .record_webhook(ev.provider, ev.event_id, body.to_vec())
            .await
            .map_err(|e| e.to_string())?;
        Ok("ok")
    }

    /// Background reconciliation for backends without (or with missed) webhooks.
    pub async fn poll_loop(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let Ok(pending) = self.db.pending_intents(50).await else {
                continue;
            };
            for p in pending {
                let stale =
                    p.expires_at.is_some_and(|e| now() > e + 3600) && p.provider != "bitcoin";
                if stale {
                    let _ = self.db.expire_intent(p.id.clone()).await;
                    continue;
                }
                if let Err(e) = self.refresh_intent(&p.id).await {
                    eprintln!("billing: refresh {} failed: {e}", p.id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        let mut c = Config::from_env();
        c.payment_backend = "fake".into();
        c.l402_enabled = true;
        c.l402_root_key = Some("k".repeat(40));
        c
    }

    #[tokio::test]
    async fn l402_end_to_end_with_fake_backend() {
        let db = Db::memory();
        let b = Billing::new(&cfg(), db.clone()).unwrap();
        let ch = b.l402_challenge("research", 120).await.unwrap();
        let preimage = b.fake.as_ref().unwrap().pay(&ch.bolt11).unwrap();
        let header = format!("L402 {}:{}", ch.macaroon.to_base64(), preimage);
        assert!(
            b.redeem_l402(&header, 121).await.is_err(),
            "under-paid call refused"
        );
        let (_, credits) = b.redeem_l402(&header, 100).await.unwrap();
        assert_eq!(credits, 120);
        assert!(b.redeem_l402(&header, 100).await.is_err(), "single use");
        assert_eq!(db.trial_balance().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn topup_via_fake_lightning_settles_once() {
        let db = Db::memory();
        let b = Billing::new(&cfg(), db.clone()).unwrap();
        let (k, _) = db.create_api_key("x".into()).await.unwrap();
        let pi = b.create_topup(&k.id, "lightning", 500).await.unwrap();
        assert_eq!(b.refresh_intent(&pi.id).await.unwrap().status, "pending");
        b.fake
            .as_ref()
            .unwrap()
            .pay(pi.payment_request.as_deref().unwrap())
            .unwrap();
        assert_eq!(b.refresh_intent(&pi.id).await.unwrap().status, "settled");
        assert_eq!(b.refresh_intent(&pi.id).await.unwrap().status, "settled");
        assert_eq!(db.balance(k.id).await.unwrap(), 500);
    }

    #[test]
    fn pricing_math() {
        let p = Price {
            endpoint: "research".into(),
            base_credits: 50,
            per_1k_tokens: 5,
            max_credits: 500,
        };
        assert_eq!(estimate_credits(&p, 12000), 110);
        assert_eq!(estimate_credits(&p, 1_000_000), 500);
        assert_eq!(actual_credits(&p, 1001), 56); // 50 + ceil(5 * 1001 / 1000)
    }
}
