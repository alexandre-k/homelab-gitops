//! PAYMENT_BACKEND=fake: in-memory invoices, paid with POST /api/v1/topups/{id}/simulate.
//! Development and tests only. Never expose a fake-backed instance publicly.

use super::{Checkout, PayStatus};
use std::collections::HashSet;
use std::sync::Mutex;

#[derive(Default)]
pub struct Fake {
    paid: Mutex<HashSet<String>>,
}

impl Fake {
    pub fn create(&self, reference: &str, _cents: i64, redirect: &str) -> Result<Checkout, String> {
        Ok(Checkout {
            external_id: format!("fake-{reference}"),
            checkout_url: format!("{redirect}#fake-checkout"),
            expires_at: crate::now() + 3600,
        })
    }

    pub fn status(&self, external_id: &str) -> PayStatus {
        if self.paid.lock().unwrap().contains(external_id) {
            PayStatus::Paid
        } else {
            PayStatus::Pending
        }
    }

    pub fn simulate(&self, external_id: &str) {
        self.paid.lock().unwrap().insert(external_id.to_string());
    }
}
