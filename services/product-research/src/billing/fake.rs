//! PAYMENT_BACKEND=fake: in-memory invoices for tests and the admin "Test L402" button.
//! Invoices are real-looking strings, not payable on the Lightning network; the admin
//! UI "pays" one and receives its preimage. Never use it with the public route.

use super::{BillingProvider, BoxFut, Invoice, Kind, PayStatus};
use crate::db::{now, random_bytes};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct Fake {
    // payment_hash hex -> (preimage hex, paid)
    invoices: Mutex<HashMap<String, (String, bool)>>,
}

impl Fake {
    /// Mark paid and reveal the preimage (what a wallet gets after paying).
    pub fn pay(&self, bolt11: &str) -> Result<String, String> {
        let hash = bolt11.strip_prefix("lnfake").ok_or("not a fake invoice")?;
        let mut m = self.invoices.lock().unwrap_or_else(|p| p.into_inner());
        let e = m.get_mut(hash).ok_or("unknown fake invoice")?;
        e.1 = true;
        Ok(e.0.clone())
    }
}

impl BillingProvider for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn create_invoice<'a>(
        &'a self,
        _amount_msat: u64,
        _memo: &'a str,
        expiry_secs: u64,
    ) -> BoxFut<'a, Invoice> {
        Box::pin(async move {
            let preimage = random_bytes::<32>();
            let hash = hex::encode(Sha256::digest(preimage));
            let mut m = self.invoices.lock().unwrap_or_else(|p| p.into_inner());
            if m.len() > 10_000 {
                m.clear();
            }
            m.insert(hash.clone(), (hex::encode(preimage), false));
            Ok(Invoice {
                external_id: hash.clone(),
                bolt11: Some(format!("lnfake{hash}")),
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
            let m = self.invoices.lock().unwrap_or_else(|p| p.into_inner());
            Ok(match m.get(external_id) {
                Some((_, true)) => PayStatus::Paid,
                Some(_) => PayStatus::Pending,
                None => PayStatus::Expired,
            })
        })
    }
}
