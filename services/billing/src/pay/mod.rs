//! Payment backends. Each one turns "add $X to this account" into a hosted checkout
//! page and later tells us whether it was paid. Amounts are always USD cents here;
//! the backend converts to BTC / sats / stablecoins at its own rate, so the ledger
//! never holds exchange-rate risk or rate logic.
//!
//! * `btcpay`: BTCPay Server Greenfield API. One checkout page offers Lightning and
//!   on-chain BTC, plus stablecoins (USDT on Liquid / Tron / Ethereum) and other
//!   coins when the matching BTCPay plugins are enabled on the store.
//! * `fake`: development only; a payment is "paid" as soon as it is simulated.
//!
//! Cards later: add a `stripe` (or merchant-of-record) variant with the same three
//! calls. The ledger, portal and service API do not change.

pub mod btcpay;
pub mod fake;

use axum::http::HeaderMap;

#[derive(Debug, Clone)]
pub struct Checkout {
    pub external_id: String,
    pub checkout_url: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayStatus {
    /// Nothing (or not enough) received yet.
    Pending,
    /// Paid in full, waiting for confirmations. Keep asking even past expiry.
    Processing,
    /// Paid in full after the invoice expired; the backend still has to confirm the
    /// payments settled. Never returned by `Provider::status`.
    PaidLate,
    Paid,
    Expired,
}

/// A verified webhook: only the provider's invoice id is trusted from it; the status
/// is always re-read from the provider API before money moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Webhook {
    pub event_id: String,
    pub external_id: String,
}

pub enum Provider {
    BtcPay(btcpay::BtcPay),
    Fake(fake::Fake),
}

impl Provider {
    pub fn from_config(cfg: &crate::config::Config) -> Result<Option<Self>, String> {
        Ok(match cfg.payment_backend.as_str() {
            "btcpay" => Some(Provider::BtcPay(btcpay::BtcPay::new(cfg)?)),
            "fake" => Some(Provider::Fake(fake::Fake::default())),
            "none" | "" => None,
            other => return Err(format!("unknown PAYMENT_BACKEND {other}")),
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Provider::BtcPay(_) => "btcpay",
            Provider::Fake(_) => "fake",
        }
    }

    /// `reference` is our payment id; it is the only thing the provider learns about us.
    pub async fn create(
        &self,
        reference: &str,
        usd_cents: i64,
        redirect_url: &str,
    ) -> Result<Checkout, String> {
        match self {
            Provider::BtcPay(p) => p.create(reference, usd_cents, redirect_url).await,
            Provider::Fake(p) => p.create(reference, usd_cents, redirect_url),
        }
    }

    pub async fn status(&self, external_id: &str) -> Result<PayStatus, String> {
        match self {
            Provider::BtcPay(p) => p.status(external_id).await,
            Provider::Fake(p) => Ok(p.status(external_id)),
        }
    }

    pub fn verify_webhook(
        &self,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Option<Webhook>, String> {
        match self {
            Provider::BtcPay(p) => p.verify_webhook(headers, body),
            Provider::Fake(_) => Err("webhooks are not supported by the fake backend".into()),
        }
    }
}
