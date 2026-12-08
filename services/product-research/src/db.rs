//! SQLite storage: double-entry credit ledger, API keys, provider-agnostic payment
//! intents, idempotent webhook log, L402 tokens, usage log, pricing and reports.
//!
//! Ledger conventions (all amounts in integer *credits*):
//!   - every journal entry's postings sum to zero (debit > 0, credit < 0)
//!   - `liability:key:<id>`  credit balance owed to an API-key holder (credit-normal)
//!   - `liability:holds`     credits reserved by in-flight requests
//!   - `asset:<provider>`    value received (lightning, bitcoin, stripe, paypay)
//!   - `revenue:usage`       prepaid credits consumed; `revenue:l402` pay-per-call
//!   - `expense:grants`      credits granted by the admin for free

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS RNG unavailable");
    b
}

pub fn random_id(prefix: &str) -> String {
    format!("{prefix}{}", hex::encode(random_bytes::<12>()))
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(data))
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS accounts (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('asset','liability','revenue','expense','equity')),
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS journal (
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  kind TEXT NOT NULL,
  ref TEXT,
  memo TEXT
);
CREATE TABLE IF NOT EXISTS postings (
  journal_id INTEGER NOT NULL REFERENCES journal(id),
  account TEXT NOT NULL REFERENCES accounts(id),
  amount INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS postings_account ON postings(account);
CREATE TABLE IF NOT EXISTS api_keys (
  id TEXT PRIMARY KEY,
  prefix TEXT NOT NULL,
  hash TEXT NOT NULL UNIQUE,
  label TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  revoked_at INTEGER,
  last_used_at INTEGER
);
CREATE TABLE IF NOT EXISTS payment_intents (
  id TEXT PRIMARY KEY,
  provider TEXT NOT NULL CHECK (provider IN ('lightning','bitcoin','stripe','paypay')),
  backend TEXT NOT NULL,
  external_tx_id TEXT NOT NULL,
  purpose TEXT NOT NULL CHECK (purpose IN ('topup','l402')),
  api_key_id TEXT REFERENCES api_keys(id),
  amount_minor INTEGER NOT NULL,
  currency TEXT NOT NULL,
  credits_granted INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','settled','expired','failed')),
  payment_hash TEXT,
  payment_request TEXT,
  checkout_url TEXT,
  address TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER,
  settled_at INTEGER,
  UNIQUE (backend, external_tx_id)
);
CREATE INDEX IF NOT EXISTS intents_status ON payment_intents(status);
CREATE TABLE IF NOT EXISTS webhook_events (
  provider TEXT NOT NULL,
  event_id TEXT NOT NULL,
  received_at INTEGER NOT NULL,
  payload_sha256 TEXT NOT NULL,
  PRIMARY KEY (provider, event_id)
);
CREATE TABLE IF NOT EXISTS l402_tokens (
  payment_hash TEXT PRIMARY KEY,
  intent_id TEXT NOT NULL REFERENCES payment_intents(id),
  endpoint TEXT NOT NULL,
  credits INTEGER NOT NULL,
  consumed_at INTEGER
);
CREATE TABLE IF NOT EXISTS usage_log (
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  payer TEXT NOT NULL,
  endpoint TEXT NOT NULL,
  model TEXT,
  prompt_tokens INTEGER NOT NULL DEFAULT 0,
  completion_tokens INTEGER NOT NULL DEFAULT 0,
  credits INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL,
  duration_ms INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS usage_ts ON usage_log(ts);
CREATE TABLE IF NOT EXISTS pricing (
  endpoint TEXT PRIMARY KEY,
  base_credits INTEGER NOT NULL,
  per_1k_tokens INTEGER NOT NULL,
  max_credits INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS reports (
  id TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  kind TEXT NOT NULL,
  query TEXT NOT NULL,
  model TEXT,
  payer TEXT NOT NULL,
  json TEXT NOT NULL
);
INSERT OR IGNORE INTO pricing VALUES ('research', 50, 5, 500);
INSERT OR IGNORE INTO pricing VALUES ('compare', 30, 5, 400);
INSERT OR IGNORE INTO pricing VALUES ('models', 0, 0, 0);
INSERT OR IGNORE INTO meta VALUES ('schema_version', '1');
"#;

#[derive(Debug)]
pub enum DbError {
    Sql(rusqlite::Error),
    Insufficient { balance: i64, needed: i64 },
    Unbalanced,
    Join,
}
impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbError::Sql(e) => write!(f, "database: {e}"),
            DbError::Insufficient { balance, needed } => {
                write!(
                    f,
                    "insufficient credits: balance {balance}, needed {needed}"
                )
            }
            DbError::Unbalanced => write!(f, "ledger entry does not balance"),
            DbError::Join => write!(f, "database worker failed"),
        }
    }
}
impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        DbError::Sql(e)
    }
}
pub type DbResult<T> = Result<T, DbError>;

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

#[derive(Clone, Debug, Serialize)]
pub struct ApiKey {
    pub id: String,
    pub prefix: String,
    pub label: String,
    pub created_at: i64,
    pub revoked_at: Option<i64>,
    pub last_used_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Price {
    pub endpoint: String,
    pub base_credits: i64,
    pub per_1k_tokens: i64,
    pub max_credits: i64,
}

/// Provider-agnostic payment intent (Lightning, on-chain, Stripe, PayPay).
#[derive(Clone, Debug, Serialize)]
pub struct PaymentIntent {
    pub id: String,
    pub provider: String,
    pub backend: String,
    pub external_tx_id: String,
    pub purpose: String,
    pub api_key_id: Option<String>,
    pub amount_minor: i64,
    pub currency: String,
    pub credits_granted: i64,
    pub status: String,
    pub payment_hash: Option<String>,
    pub payment_request: Option<String>,
    pub checkout_url: Option<String>,
    pub address: Option<String>,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub settled_at: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub payer: String,
    pub endpoint: String,
    pub model: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub credits: i64,
    pub status: String,
    pub duration_ms: i64,
}

fn ensure_account(tx: &Transaction, id: &str) -> rusqlite::Result<()> {
    let kind = id.split(':').next().unwrap_or("liability");
    tx.execute(
        "INSERT OR IGNORE INTO accounts (id, kind, created_at) VALUES (?1, ?2, ?3)",
        params![id, kind, now()],
    )?;
    Ok(())
}

/// Write one balanced journal entry inside an open transaction.
pub fn post(
    tx: &Transaction,
    kind: &str,
    reference: &str,
    memo: &str,
    lines: &[(&str, i64)],
) -> DbResult<()> {
    if lines.iter().map(|l| l.1).sum::<i64>() != 0 {
        return Err(DbError::Unbalanced);
    }
    tx.execute(
        "INSERT INTO journal (ts, kind, ref, memo) VALUES (?1, ?2, ?3, ?4)",
        params![now(), kind, reference, memo],
    )?;
    let jid = tx.last_insert_rowid();
    for (account, amount) in lines {
        if *amount == 0 {
            continue;
        }
        ensure_account(tx, account)?;
        tx.execute(
            "INSERT INTO postings (journal_id, account, amount) VALUES (?1, ?2, ?3)",
            params![jid, account, amount],
        )?;
    }
    Ok(())
}

/// Credit-normal balance (liabilities / revenue): what the account holder is owed.
fn credit_balance(c: &Connection, account: &str) -> rusqlite::Result<i64> {
    c.query_row(
        "SELECT COALESCE(-SUM(amount), 0) FROM postings WHERE account = ?1",
        [account],
        |r| r.get(0),
    )
}

pub fn key_account(key_id: &str) -> String {
    format!("liability:key:{key_id}")
}

fn intent_from_row(r: &rusqlite::Row) -> rusqlite::Result<PaymentIntent> {
    Ok(PaymentIntent {
        id: r.get("id")?,
        provider: r.get("provider")?,
        backend: r.get("backend")?,
        external_tx_id: r.get("external_tx_id")?,
        purpose: r.get("purpose")?,
        api_key_id: r.get("api_key_id")?,
        amount_minor: r.get("amount_minor")?,
        currency: r.get("currency")?,
        credits_granted: r.get("credits_granted")?,
        status: r.get("status")?,
        payment_hash: r.get("payment_hash")?,
        payment_request: r.get("payment_request")?,
        checkout_url: r.get("checkout_url")?,
        address: r.get("address")?,
        created_at: r.get("created_at")?,
        expires_at: r.get("expires_at")?,
        settled_at: r.get("settled_at")?,
    })
}

impl Db {
    pub fn open(path: &str) -> DbResult<Self> {
        if let Some(dir) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let c = Connection::open(path)?;
        // Small page cache + no mmap keeps RSS flat; WAL for concurrent readers.
        c.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;
             PRAGMA cache_size=-1024; PRAGMA mmap_size=0; PRAGMA temp_store=FILE;
             PRAGMA busy_timeout=5000;",
        )?;
        c.execute_batch(SCHEMA)?;
        Ok(Db(Arc::new(Mutex::new(c))))
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        c.execute_batch(SCHEMA).unwrap();
        Db(Arc::new(Mutex::new(c)))
    }

    /// Run a closure on the connection in the blocking pool.
    pub async fn call<F, R>(&self, f: F) -> DbResult<R>
    where
        F: FnOnce(&mut Connection) -> DbResult<R> + Send + 'static,
        R: Send + 'static,
    {
        let db = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = db.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut c)
        })
        .await
        .map_err(|_| DbError::Join)?
    }

    // ── API keys ────────────────────────────────────────────────────────────
    /// Returns (key record, plaintext key). Only the SHA-256 is stored.
    pub async fn create_api_key(&self, label: String) -> DbResult<(ApiKey, String)> {
        self.call(move |c| {
            let secret = format!("pr_live_{}", hex::encode(random_bytes::<24>()));
            let id = random_id("key_");
            let prefix = secret[..16].to_string();
            let ts = now();
            c.execute(
                "INSERT INTO api_keys (id, prefix, hash, label, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, prefix, sha256_hex(secret.as_bytes()), label, ts],
            )?;
            Ok((
                ApiKey { id, prefix, label, created_at: ts, revoked_at: None, last_used_at: None },
                secret,
            ))
        })
        .await
    }

    pub async fn find_api_key(&self, secret: String) -> DbResult<Option<ApiKey>> {
        self.call(move |c| {
            let hash = sha256_hex(secret.as_bytes());
            let k = c
                .query_row(
                    "SELECT id, prefix, label, created_at, revoked_at, last_used_at FROM api_keys
                     WHERE hash = ?1 AND revoked_at IS NULL",
                    [&hash],
                    |r| {
                        Ok(ApiKey {
                            id: r.get(0)?,
                            prefix: r.get(1)?,
                            label: r.get(2)?,
                            created_at: r.get(3)?,
                            revoked_at: r.get(4)?,
                            last_used_at: r.get(5)?,
                        })
                    },
                )
                .optional()?;
            if let Some(k) = &k {
                c.execute(
                    "UPDATE api_keys SET last_used_at = ?1 WHERE id = ?2",
                    params![now(), k.id],
                )?;
            }
            Ok(k)
        })
        .await
    }

    pub async fn key_exists(&self, id: String) -> DbResult<bool> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM api_keys WHERE id = ?1 AND revoked_at IS NULL",
                [id],
                |r| r.get::<_, i64>(0),
            )? > 0)
        })
        .await
    }

    pub async fn revoke_api_key(&self, id: String) -> DbResult<bool> {
        self.call(move |c| {
            Ok(c.execute(
                "UPDATE api_keys SET revoked_at = ?1 WHERE id = ?2 AND revoked_at IS NULL",
                params![now(), id],
            )? == 1)
        })
        .await
    }

    pub async fn list_api_keys(&self) -> DbResult<Vec<Value>> {
        self.call(|c| {
            let mut st = c.prepare(
                "SELECT k.id, k.prefix, k.label, k.created_at, k.revoked_at, k.last_used_at,
                        COALESCE((SELECT -SUM(amount) FROM postings WHERE account = 'liability:key:' || k.id), 0)
                 FROM api_keys k ORDER BY k.created_at DESC LIMIT 500",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?, "prefix": r.get::<_, String>(1)?,
                        "label": r.get::<_, String>(2)?, "created_at": r.get::<_, i64>(3)?,
                        "revoked_at": r.get::<_, Option<i64>>(4)?, "last_used_at": r.get::<_, Option<i64>>(5)?,
                        "balance": r.get::<_, i64>(6)?,
                    }))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn balance(&self, key_id: String) -> DbResult<i64> {
        self.call(move |c| Ok(credit_balance(c, &key_account(&key_id))?))
            .await
    }

    // ── Metering: hold → settle ─────────────────────────────────────────────
    /// Reserve `credits` from a key atomically; fails without side effects if short.
    pub async fn hold(&self, key_id: String, request_id: String, credits: i64) -> DbResult<i64> {
        self.call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let acct = key_account(&key_id);
            let bal = credit_balance(&tx, &acct)?;
            if bal < credits {
                return Err(DbError::Insufficient {
                    balance: bal,
                    needed: credits,
                });
            }
            post(
                &tx,
                "usage_hold",
                &request_id,
                "reserve",
                &[(&acct, credits), ("liability:holds", -credits)],
            )?;
            tx.commit()?;
            Ok(bal - credits)
        })
        .await
    }

    /// Release a hold: `actual` (<= held) becomes revenue, the rest is refunded.
    /// Returns the key's remaining balance.
    pub async fn settle(
        &self,
        key_id: String,
        request_id: String,
        held: i64,
        actual: i64,
    ) -> DbResult<i64> {
        self.call(move |c| {
            let actual = actual.clamp(0, held);
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let acct = key_account(&key_id);
            post(
                &tx,
                "usage_settle",
                &request_id,
                "settle",
                &[
                    ("liability:holds", held),
                    ("revenue:usage", -actual),
                    (&acct, -(held - actual)),
                ],
            )?;
            let bal = credit_balance(&tx, &acct)?;
            tx.commit()?;
            Ok(bal)
        })
        .await
    }

    pub async fn grant(&self, key_id: String, credits: i64, memo: String) -> DbResult<i64> {
        self.call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let acct = key_account(&key_id);
            post(
                &tx,
                "grant",
                &key_id,
                &memo,
                &[("expense:grants", credits), (&acct, -credits)],
            )?;
            let bal = credit_balance(&tx, &acct)?;
            tx.commit()?;
            Ok(bal)
        })
        .await
    }

    // ── Payment intents ─────────────────────────────────────────────────────
    pub async fn insert_intent(&self, p: PaymentIntent) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO payment_intents (id, provider, backend, external_tx_id, purpose, api_key_id,
                   amount_minor, currency, credits_granted, status, payment_hash, payment_request,
                   checkout_url, address, created_at, expires_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
                params![
                    p.id, p.provider, p.backend, p.external_tx_id, p.purpose, p.api_key_id,
                    p.amount_minor, p.currency, p.credits_granted, p.status, p.payment_hash,
                    p.payment_request, p.checkout_url, p.address, p.created_at, p.expires_at
                ],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn get_intent(&self, id: String) -> DbResult<Option<PaymentIntent>> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT * FROM payment_intents WHERE id = ?1",
                [id],
                intent_from_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn find_intent(
        &self,
        backend: String,
        external_tx_id: String,
    ) -> DbResult<Option<PaymentIntent>> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT * FROM payment_intents WHERE backend = ?1 AND external_tx_id = ?2",
                [backend, external_tx_id],
                intent_from_row,
            )
            .optional()?)
        })
        .await
    }

    pub async fn pending_intents(&self, limit: i64) -> DbResult<Vec<PaymentIntent>> {
        self.call(move |c| {
            let mut st = c.prepare(
                "SELECT * FROM payment_intents WHERE status = 'pending' AND purpose = 'topup'
                 ORDER BY created_at DESC LIMIT ?1",
            )?;
            Ok(st
                .query_map([limit], intent_from_row)?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn list_intents(&self, limit: i64) -> DbResult<Vec<PaymentIntent>> {
        self.call(move |c| {
            let mut st =
                c.prepare("SELECT * FROM payment_intents ORDER BY created_at DESC LIMIT ?1")?;
            Ok(st
                .query_map([limit], intent_from_row)?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn expire_intent(&self, id: String) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "UPDATE payment_intents SET status = 'expired' WHERE id = ?1 AND status = 'pending'",
                [id],
            )?;
            Ok(())
        })
        .await
    }

    /// Idempotently settle a top-up intent: the first caller flips pending→settled and
    /// posts the ledger entry in the same transaction; later callers get `false`.
    pub async fn settle_intent(&self, id: String) -> DbResult<bool> {
        self.call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let p = tx
                .query_row(
                    "SELECT * FROM payment_intents WHERE id = ?1",
                    [&id],
                    intent_from_row,
                )
                .optional()?;
            let Some(p) = p else { return Ok(false) };
            if p.status == "settled" {
                return Ok(false);
            }
            // A late payment of an "expired" invoice is still money received: credit it.
            tx.execute(
                "UPDATE payment_intents SET status = 'settled', settled_at = ?1 WHERE id = ?2",
                params![now(), id],
            )?;
            let asset = format!("asset:{}", p.provider);
            match (p.purpose.as_str(), &p.api_key_id) {
                ("topup", Some(k)) => post(
                    &tx,
                    "topup",
                    &p.id,
                    &format!("{} {} {}", p.amount_minor, p.currency, p.backend),
                    &[
                        (&asset, p.credits_granted),
                        (&key_account(k), -p.credits_granted),
                    ],
                )?,
                _ => post(
                    &tx,
                    "l402",
                    &p.id,
                    &p.backend,
                    &[
                        (&asset, p.credits_granted),
                        ("revenue:l402", -p.credits_granted),
                    ],
                )?,
            }
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Returns true if this (provider, event_id) was not seen before.
    pub async fn record_webhook(
        &self,
        provider: String,
        event_id: String,
        payload: Vec<u8>,
    ) -> DbResult<bool> {
        self.call(move |c| {
            Ok(c.execute(
                "INSERT OR IGNORE INTO webhook_events (provider, event_id, received_at, payload_sha256)
                 VALUES (?1, ?2, ?3, ?4)",
                params![provider, event_id, now(), sha256_hex(&payload)],
            )? == 1)
        })
        .await
    }

    // ── L402 ────────────────────────────────────────────────────────────────
    pub async fn insert_l402(
        &self,
        payment_hash: String,
        intent_id: String,
        endpoint: String,
        credits: i64,
    ) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO l402_tokens (payment_hash, intent_id, endpoint, credits) VALUES (?1, ?2, ?3, ?4)",
                params![payment_hash, intent_id, endpoint, credits],
            )?;
            Ok(())
        })
        .await
    }

    /// Consume a paid L402 token once (the preimage proved payment). Settles the
    /// intent and books the revenue in the same transaction.
    pub async fn consume_l402(&self, payment_hash: String) -> DbResult<Option<(String, i64)>> {
        self.call(move |c| {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, String, i64)> = tx
                .query_row(
                    "SELECT intent_id, endpoint, credits FROM l402_tokens WHERE payment_hash = ?1 AND consumed_at IS NULL",
                    [&payment_hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((intent_id, endpoint, credits)) = row else { return Ok(None) };
            tx.execute("UPDATE l402_tokens SET consumed_at = ?1 WHERE payment_hash = ?2", params![now(), payment_hash])?;
            let changed = tx.execute(
                "UPDATE payment_intents SET status = 'settled', settled_at = ?1 WHERE id = ?2 AND status != 'settled'",
                params![now(), intent_id],
            )?;
            if changed == 1 {
                post(&tx, "l402", &intent_id, "pay-per-call", &[("asset:lightning", credits), ("revenue:l402", -credits)])?;
            }
            tx.commit()?;
            Ok(Some((endpoint, credits)))
        })
        .await
    }

    /// Give a consumed token back (the paid request failed on our side). Revenue
    /// stays booked; the next consume finds the intent settled and posts nothing.
    pub async fn restore_l402(&self, payment_hash: String) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "UPDATE l402_tokens SET consumed_at = NULL WHERE payment_hash = ?1",
                [payment_hash],
            )?;
            Ok(())
        })
        .await
    }

    // ── Usage, pricing, reports, stats ──────────────────────────────────────
    pub async fn log_usage(&self, u: Usage) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO usage_log (ts, payer, endpoint, model, prompt_tokens, completion_tokens, credits, status, duration_ms)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![now(), u.payer, u.endpoint, u.model, u.prompt_tokens, u.completion_tokens, u.credits, u.status, u.duration_ms],
            )?;
            // Bounded growth on a small volume: keep the last 50k rows.
            c.execute("DELETE FROM usage_log WHERE id <= (SELECT MAX(id) - 50000 FROM usage_log)", [])?;
            Ok(())
        })
        .await
    }

    pub async fn price(&self, endpoint: String) -> DbResult<Price> {
        self.call(move |c| {
            Ok(c.query_row(
                "SELECT endpoint, base_credits, per_1k_tokens, max_credits FROM pricing WHERE endpoint = ?1",
                [&endpoint],
                |r| Ok(Price { endpoint: r.get(0)?, base_credits: r.get(1)?, per_1k_tokens: r.get(2)?, max_credits: r.get(3)? }),
            )
            .optional()?
            .unwrap_or(Price { endpoint, base_credits: 0, per_1k_tokens: 0, max_credits: 0 }))
        })
        .await
    }

    pub async fn list_pricing(&self) -> DbResult<Vec<Price>> {
        self.call(|c| {
            let mut st = c.prepare("SELECT endpoint, base_credits, per_1k_tokens, max_credits FROM pricing ORDER BY endpoint")?;
            Ok(st
                .query_map([], |r| Ok(Price { endpoint: r.get(0)?, base_credits: r.get(1)?, per_1k_tokens: r.get(2)?, max_credits: r.get(3)? }))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn set_price(&self, p: Price) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO pricing (endpoint, base_credits, per_1k_tokens, max_credits) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(endpoint) DO UPDATE SET base_credits = excluded.base_credits,
                   per_1k_tokens = excluded.per_1k_tokens, max_credits = excluded.max_credits",
                params![p.endpoint, p.base_credits.max(0), p.per_1k_tokens.max(0), p.max_credits.max(p.base_credits).max(0)],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn save_report(
        &self,
        id: String,
        kind: String,
        query: String,
        model: String,
        payer: String,
        body: Value,
    ) -> DbResult<()> {
        self.call(move |c| {
            c.execute(
                "INSERT INTO reports (id, created_at, kind, query, model, payer, json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![id, now(), kind, query, model, payer, body.to_string()],
            )?;
            c.execute("DELETE FROM reports WHERE created_at < ?1", [now() - 90 * 86400])?;
            Ok(())
        })
        .await
    }

    pub async fn get_report(&self, id: String) -> DbResult<Option<Value>> {
        self.call(move |c| {
            let s: Option<String> = c
                .query_row("SELECT json FROM reports WHERE id = ?1", [id], |r| r.get(0))
                .optional()?;
            Ok(s.and_then(|s| serde_json::from_str(&s).ok()))
        })
        .await
    }

    pub async fn list_reports(&self, limit: i64) -> DbResult<Vec<Value>> {
        self.call(move |c| {
            let mut st = c.prepare("SELECT id, created_at, kind, query, model, payer FROM reports ORDER BY created_at DESC LIMIT ?1")?;
            Ok(st
                .query_map([limit], |r| {
                    Ok(json!({"id": r.get::<_, String>(0)?, "created_at": r.get::<_, i64>(1)?, "kind": r.get::<_, String>(2)?,
                              "query": r.get::<_, String>(3)?, "model": r.get::<_, Option<String>>(4)?, "payer": r.get::<_, String>(5)?}))
                })?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn stats(&self) -> DbResult<Value> {
        self.call(|c| {
            let mut st = c.prepare(
                "SELECT account, -SUM(amount) FROM postings WHERE account LIKE 'revenue:%' OR account = 'liability:holds'
                 OR account LIKE 'asset:%' OR account = 'expense:grants' GROUP BY account",
            )?;
            let mut accounts = serde_json::Map::new();
            for r in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
                let (a, v) = r?;
                // Show assets/expenses debit-normal (positive = received / granted).
                let v = if a.starts_with("asset:") || a.starts_with("expense:") { -v } else { v };
                accounts.insert(a, json!(v));
            }
            let outstanding: i64 = c.query_row(
                "SELECT COALESCE(-SUM(amount), 0) FROM postings WHERE account LIKE 'liability:key:%'",
                [],
                |r| r.get(0),
            )?;
            let mut st = c.prepare(
                "SELECT ts, payer, endpoint, model, prompt_tokens, completion_tokens, credits, status, duration_ms
                 FROM usage_log ORDER BY id DESC LIMIT 100",
            )?;
            let usage = st
                .query_map([], |r| {
                    Ok(json!({"ts": r.get::<_, i64>(0)?, "payer": r.get::<_, String>(1)?, "endpoint": r.get::<_, String>(2)?,
                              "model": r.get::<_, Option<String>>(3)?, "prompt_tokens": r.get::<_, i64>(4)?,
                              "completion_tokens": r.get::<_, i64>(5)?, "credits": r.get::<_, i64>(6)?,
                              "status": r.get::<_, String>(7)?, "duration_ms": r.get::<_, i64>(8)?}))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let day: (i64, i64) = c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(credits), 0) FROM usage_log WHERE ts > ?1",
                [now() - 86400],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(json!({
                "accounts": accounts,
                "outstanding_customer_credits": outstanding,
                "last_24h": {"calls": day.0, "credits": day.1},
                "recent_usage": usage,
            }))
        })
        .await
    }

    /// Sum of all postings; must always be 0 (exposed on /healthz?deep=1 and in tests).
    pub async fn trial_balance(&self) -> DbResult<i64> {
        self.call(|c| {
            Ok(
                c.query_row("SELECT COALESCE(SUM(amount), 0) FROM postings", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn intent(id: &str, key: Option<&str>, purpose: &str, credits: i64) -> PaymentIntent {
        PaymentIntent {
            id: id.into(),
            provider: "lightning".into(),
            backend: "fake".into(),
            external_tx_id: format!("ext-{id}"),
            purpose: purpose.into(),
            api_key_id: key.map(Into::into),
            amount_minor: credits,
            currency: "SAT".into(),
            credits_granted: credits,
            status: "pending".into(),
            payment_hash: Some(format!("hash-{id}")),
            payment_request: None,
            checkout_url: None,
            address: None,
            created_at: now(),
            expires_at: None,
            settled_at: None,
        }
    }

    #[tokio::test]
    async fn topup_hold_settle_is_balanced_and_idempotent() {
        let db = Db::memory();
        let (k, secret) = db.create_api_key("t".into()).await.unwrap();
        assert!(secret.starts_with("pr_live_"));
        assert_eq!(db.find_api_key(secret).await.unwrap().unwrap().id, k.id);

        db.insert_intent(intent("pi_1", Some(&k.id), "topup", 1000))
            .await
            .unwrap();
        assert!(db.settle_intent("pi_1".into()).await.unwrap());
        assert!(
            !db.settle_intent("pi_1".into()).await.unwrap(),
            "second settle must be a no-op"
        );
        assert_eq!(db.balance(k.id.clone()).await.unwrap(), 1000);

        assert_eq!(db.hold(k.id.clone(), "r1".into(), 300).await.unwrap(), 700);
        assert_eq!(
            db.settle(k.id.clone(), "r1".into(), 300, 120)
                .await
                .unwrap(),
            880
        );
        assert!(matches!(
            db.hold(k.id.clone(), "r2".into(), 5000).await,
            Err(DbError::Insufficient {
                balance: 880,
                needed: 5000
            })
        ));
        // actual > held is clamped: never overdraws
        db.hold(k.id.clone(), "r3".into(), 80).await.unwrap();
        assert_eq!(
            db.settle(k.id.clone(), "r3".into(), 80, 9999)
                .await
                .unwrap(),
            800
        );
        assert_eq!(db.trial_balance().await.unwrap(), 0);
        let s = db.stats().await.unwrap();
        assert_eq!(s["accounts"]["revenue:usage"], 200);
        assert_eq!(s["accounts"]["asset:lightning"], 1000);
    }

    #[tokio::test]
    async fn l402_token_is_single_use() {
        let db = Db::memory();
        db.insert_intent(intent("pi_l", None, "l402", 50))
            .await
            .unwrap();
        db.insert_l402("ph".into(), "pi_l".into(), "research".into(), 50)
            .await
            .unwrap();
        assert_eq!(
            db.consume_l402("ph".into()).await.unwrap(),
            Some(("research".into(), 50))
        );
        assert_eq!(db.consume_l402("ph".into()).await.unwrap(), None);
        assert_eq!(db.trial_balance().await.unwrap(), 0);
        assert_eq!(db.stats().await.unwrap()["accounts"]["revenue:l402"], 50);
    }

    #[tokio::test]
    async fn webhook_events_dedupe() {
        let db = Db::memory();
        assert!(
            db.record_webhook("stripe".into(), "evt_1".into(), b"x".to_vec())
                .await
                .unwrap()
        );
        assert!(
            !db.record_webhook("stripe".into(), "evt_1".into(), b"x".to_vec())
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn unbalanced_entries_are_rejected() {
        let db = Db::memory();
        let r = db
            .call(|c| {
                let tx = c.transaction()?;
                post(&tx, "bad", "", "", &[("asset:x", 5), ("revenue:y", -4)])
            })
            .await;
        assert!(matches!(r, Err(DbError::Unbalanced)));
    }
}
