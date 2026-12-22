//! PostgreSQL storage: anonymous accounts, API keys, a double-entry ledger in
//! micro-USD, holds, payment intents and the retention jobs.
//!
//! Ledger conventions (all amounts are i64 micro-USD, 1 USD = 1_000_000):
//! * every entry's postings sum to zero (checked in code, and `/readyz` checks
//!   that all balances sum to zero);
//! * `wallet:<account id>` is what the customer can spend; a CHECK constraint keeps
//!   it >= 0, so overspending is impossible even under races;
//! * `holds` carries money reserved for in-flight requests;
//! * `revenue:<service>`, `revenue:forfeited`, `asset:<provider>`, `expense:grants`.
//!
//! | event          | postings                                                     |
//! |----------------|--------------------------------------------------------------|
//! | top-up settled | asset:<provider> −x, wallet +x                               |
//! | hold           | wallet −x, holds +x                                          |
//! | capture        | holds −x, revenue:<svc> +used, wallet +(x−used)              |
//! | charge         | wallet −x, revenue:<svc> +x                                  |
//! | grant          | expense:grants −x, wallet +x                                 |
//! | delete account | wallet −w, holds −h, revenue:forfeited +(w+h)                |

use crate::ids::{self, Credential};
use deadpool_postgres::{GenericClient, Manager, ManagerConfig, Pool, RecyclingMethod};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_postgres::NoTls;
use tokio_postgres::error::SqlState;

pub const MICROS_PER_USD: i64 = 1_000_000;
pub const MICROS_PER_CENT: i64 = 10_000;

#[derive(Debug)]
pub enum Error {
    Unauthorized,
    /// Valid credential, but its API key is not scoped for this service.
    Forbidden,
    NotFound,
    InsufficientFunds {
        balance: i64,
    },
    /// The API key's own spending limit (set when a site was connected) would be
    /// exceeded. The wallet may still have money.
    KeyLimit {
        limit: i64,
        spent: i64,
    },
    BadRequest(String),
    Db(String),
}

impl From<tokio_postgres::Error> for Error {
    fn from(e: tokio_postgres::Error) -> Self {
        Error::Db(e.to_string())
    }
}
impl From<deadpool_postgres::PoolError> for Error {
    fn from(e: deadpool_postgres::PoolError) -> Self {
        Error::Db(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE accounts (
    id          TEXT PRIMARY KEY,
    number_hash BYTEA NOT NULL UNIQUE,
    -- Day granularity only: enough for the inactivity purge, useless for tracking.
    created_on  DATE NOT NULL DEFAULT CURRENT_DATE,
    active_on   DATE NOT NULL DEFAULT CURRENT_DATE
);
CREATE TABLE api_keys (
    id         TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    key_hash   BYTEA NOT NULL UNIQUE,
    label      TEXT NOT NULL DEFAULT '',
    -- Empty = every service.
    services   TEXT[] NOT NULL DEFAULT '{}',
    created_on DATE NOT NULL DEFAULT CURRENT_DATE
);
CREATE INDEX api_keys_account ON api_keys(account_id);
CREATE TABLE balances (
    account TEXT PRIMARY KEY,
    amount  BIGINT NOT NULL DEFAULT 0,
    CONSTRAINT wallet_not_negative CHECK (account NOT LIKE 'wallet:%' OR amount >= 0)
);
CREATE TABLE entries (
    id      BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Hour granularity: usage timing is not kept more precisely than that.
    at      TIMESTAMPTZ NOT NULL DEFAULT date_trunc('hour', now()),
    kind    TEXT NOT NULL,
    service TEXT
);
CREATE INDEX entries_at ON entries(at);
CREATE TABLE postings (
    entry_id BIGINT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    account  TEXT NOT NULL,
    amount   BIGINT NOT NULL
);
CREATE INDEX postings_entry ON postings(entry_id);
CREATE INDEX postings_account ON postings(account);
CREATE TABLE holds (
    id         TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    service    TEXT NOT NULL,
    amount     BIGINT NOT NULL CHECK (amount > 0),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX holds_expiry ON holds(expires_at);
CREATE TABLE payments (
    id            TEXT PRIMARY KEY,
    account_id    TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    provider      TEXT NOT NULL,
    external_id   TEXT NOT NULL,
    amount_micros BIGINT NOT NULL CHECK (amount_micros > 0),
    status        TEXT NOT NULL DEFAULT 'pending',
    checkout_url  TEXT,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at    TIMESTAMPTZ NOT NULL,
    settled_at    TIMESTAMPTZ,
    UNIQUE (provider, external_id)
);
CREATE INDEX payments_pending ON payments(status) WHERE status = 'pending';
CREATE TABLE webhook_events (
    provider    TEXT NOT NULL,
    event_id    TEXT NOT NULL,
    received_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (provider, event_id)
);
"#,
r#"
CREATE TABLE oauth_links (
    subject_hash BYTEA PRIMARY KEY,
    account_id   TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    created_on   DATE NOT NULL DEFAULT CURRENT_DATE
);
CREATE INDEX oauth_links_account ON oauth_links(account_id);
"#,
r#"
ALTER TABLE payments ADD COLUMN app TEXT;
"#,
r#"
-- Per-key spending limit (NULL = no limit) and what the key has spent so far.
ALTER TABLE api_keys ADD COLUMN limit_micros BIGINT CHECK (limit_micros >= 0);
ALTER TABLE api_keys ADD COLUMN spent_micros BIGINT NOT NULL DEFAULT 0;
-- Which key took a hold, so open holds count against that key's limit.
ALTER TABLE holds ADD COLUMN key_id TEXT REFERENCES api_keys(id) ON DELETE SET NULL;
CREATE INDEX holds_key ON holds(key_id) WHERE key_id IS NOT NULL;
"#,
r#"
-- How a key was made: `app` is set when a registered site got it through Connect
-- (and `app_origin` is the site it was handed to); NULL = made by hand.
ALTER TABLE api_keys ADD COLUMN app TEXT;
ALTER TABLE api_keys ADD COLUMN app_origin TEXT;
-- Day granularity, like accounts.active_on.
ALTER TABLE api_keys ADD COLUMN last_used_on DATE;
-- The key stops working after this day (NULL = never).
ALTER TABLE api_keys ADD COLUMN expires_on DATE;
-- Which key spent, so usage can be shown per connected app. Folded away with the
-- rest of the entry by the ledger retention job.
ALTER TABLE entries ADD COLUMN key_id TEXT;
"#];

#[derive(Clone)]
pub struct Db {
    pub pool: Pool,
    pepper: Vec<u8>,
    /// At most 2 Argon2id hashes at once (8 MiB each).
    hashing: Arc<Semaphore>,
    /// In-memory only: HMAC(pepper, number) -> (account id, cached at). Spares
    /// services that send the account number on every request the Argon2 cost.
    cache: Arc<Mutex<HashMap<String, (String, Instant)>>>,
}

const CACHE_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, serde::Serialize)]
pub struct ApiKeyInfo {
    pub id: String,
    pub label: String,
    pub services: Vec<String>,
    pub created_on: String,
    /// None = no limit.
    pub limit_micros: Option<i64>,
    pub spent_micros: i64,
    /// Registered app that received the key through Connect; None = made by hand.
    pub app: Option<String>,
    /// The site origin the key was handed to (Connect keys only).
    pub app_origin: Option<String>,
    pub last_used_on: Option<String>,
    pub expires_on: Option<String>,
}

/// What a new key looks like. `expires_on` is a `YYYY-MM-DD` day.
#[derive(Debug, Clone, Default)]
pub struct KeySpec {
    pub label: String,
    pub services: Vec<String>,
    pub limit: Option<i64>,
    pub app: Option<String>,
    pub app_origin: Option<String>,
    pub expires_on: Option<String>,
}

/// Changes to an existing key. `None` leaves a field as it is; for the optional
/// fields `Some(None)` clears it.
#[derive(Debug, Clone, Default)]
pub struct KeyUpdate {
    pub label: Option<String>,
    pub limit: Option<Option<i64>>,
    pub expires_on: Option<Option<String>>,
}

/// Spending in one hour, for one service and (when known) one key.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UsageRow {
    /// Unix seconds at the start of the hour.
    pub hour: i64,
    pub service: String,
    pub key_id: Option<String>,
    pub micros: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Payment {
    pub id: String,
    pub provider: String,
    pub amount_micros: i64,
    pub status: String,
    pub checkout_url: Option<String>,
    pub app: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Hold {
    pub id: String,
    pub account_id: String,
    pub amount: i64,
    pub balance: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPayment {
    pub id: String,
    pub provider: String,
    pub external_id: String,
    pub expired: bool,
}

pub fn wallet(account_id: &str) -> String {
    format!("wallet:{account_id}")
}

fn is_check_violation(e: &tokio_postgres::Error) -> bool {
    e.code() == Some(&SqlState::CHECK_VIOLATION)
}

impl Db {
    pub async fn connect(url: &str, pool_size: usize, pepper: Vec<u8>) -> Result<Self> {
        let pg: tokio_postgres::Config = url
            .parse()
            .map_err(|e: tokio_postgres::Error| Error::Db(format!("DATABASE_URL: {e}")))?;
        let mgr = Manager::from_config(
            pg,
            NoTls,
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        let pool = Pool::builder(mgr)
            .max_size(pool_size)
            .runtime(deadpool_postgres::Runtime::Tokio1)
            .build()
            .map_err(|e| Error::Db(e.to_string()))?;
        Ok(Db {
            pool,
            pepper,
            hashing: Arc::new(Semaphore::new(2)),
            cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub async fn migrate(&self) -> Result<()> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        // Serialize concurrent migrators (rolling updates).
        tx.execute("SELECT pg_advisory_xact_lock(724_118_001)", &[])
            .await?;
        tx.batch_execute("CREATE TABLE IF NOT EXISTS schema_version (version INT PRIMARY KEY)")
            .await?;
        let v: i32 = tx
            .query_one("SELECT COALESCE(MAX(version), 0) FROM schema_version", &[])
            .await?
            .get(0);
        for (i, m) in MIGRATIONS.iter().enumerate().skip(v as usize) {
            tx.batch_execute(m).await?;
            tx.execute(
                "INSERT INTO schema_version (version) VALUES ($1)",
                &[&(i as i32 + 1)],
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    // ── ledger core ─────────────────────────────────────────────────────────────

    async fn post<C: GenericClient>(
        c: &C,
        kind: &str,
        service: Option<&str>,
        postings: &[(String, i64)],
    ) -> std::result::Result<(), tokio_postgres::Error> {
        Self::post_for_key(c, kind, service, None, postings).await
    }

    /// `post`, recording which API key spent (None = the account number itself).
    async fn post_for_key<C: GenericClient>(
        c: &C,
        kind: &str,
        service: Option<&str>,
        key_id: Option<&str>,
        postings: &[(String, i64)],
    ) -> std::result::Result<(), tokio_postgres::Error> {
        let sum: i64 = postings.iter().map(|(_, a)| a).sum();
        assert_eq!(sum, 0, "unbalanced ledger entry {kind}");
        let id: i64 = c
            .query_one(
                "INSERT INTO entries (kind, service, key_id) VALUES ($1, $2, $3) RETURNING id",
                &[&kind, &service, &key_id],
            )
            .await?
            .get(0);
        for (acct, amount) in postings.iter().filter(|(_, a)| *a != 0) {
            c.execute(
                "INSERT INTO postings (entry_id, account, amount) VALUES ($1, $2, $3)",
                &[&id, acct, amount],
            )
            .await?;
            // UPDATE first: an INSERT .. ON CONFLICT would test the CHECK constraint
            // against the proposed (negative) row before noticing the conflict.
            let n = c
                .execute(
                    "UPDATE balances SET amount = amount + $2 WHERE account = $1",
                    &[acct, amount],
                )
                .await?;
            if n == 0 {
                c.execute(
                    "INSERT INTO balances (account, amount) VALUES ($1, $2)
                     ON CONFLICT (account) DO UPDATE SET amount = balances.amount + EXCLUDED.amount",
                    &[acct, amount],
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn balance_of<C: GenericClient>(c: &C, account_id: &str) -> Result<i64> {
        Ok(c.query_opt(
            "SELECT amount FROM balances WHERE account = $1",
            &[&wallet(account_id)],
        )
        .await?
        .map(|r| r.get(0))
        .unwrap_or(0))
    }

    pub async fn balance(&self, account_id: &str) -> Result<i64> {
        let c = self.pool.get().await?;
        Self::balance_of(&c, account_id).await
    }

    /// Sum of every balance. Must be 0 for a consistent ledger.
    pub async fn trial_balance(&self) -> Result<i64> {
        let c = self.pool.get().await?;
        let r = c
            .query_one("SELECT COALESCE(SUM(amount), 0)::BIGINT FROM balances", &[])
            .await?;
        Ok(r.get(0))
    }

    /// Outstanding prepaid customer liability (wallets + active holds) in micro-USD.
    pub async fn total_liability(&self) -> Result<i64> {
        let c = self.pool.get().await?;
        let r = c
            .query_one(
                "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM balances
                 WHERE account LIKE 'wallet:%' OR account = 'holds'",
                &[],
            )
            .await?;
        Ok(r.get(0))
    }

    // ── accounts and credentials ─────────────────────────────────────────────────

    /// Returns (account id, account number digits). The number is never stored.
    async fn number_hash(&self, digits: &str) -> Result<Vec<u8>> {
        let _permit = self
            .hashing
            .acquire()
            .await
            .map_err(|e| Error::Db(e.to_string()))?;
        let (pepper, digits) = (self.pepper.clone(), digits.to_string());
        tokio::task::spawn_blocking(move || ids::account_hash(&pepper, &digits))
            .await
            .map_err(|e| Error::Db(e.to_string()))
    }

    fn cache_key(&self, digits: &str) -> String {
        ids::hmac_hex(&self.pepper, &[b"cache:", digits.as_bytes()])
    }

    pub async fn create_account(&self) -> Result<(String, String)> {
        for _ in 0..5 {
            let number = ids::new_account_number();
            let id = ids::random_id("acc_");
            let hash = self.number_hash(&number).await?;
            let c = self.pool.get().await?;
            let n = c
                .execute(
                    "INSERT INTO accounts (id, number_hash) VALUES ($1, $2) ON CONFLICT DO NOTHING",
                    &[&id, &hash],
                )
                .await?;
            if n == 1 {
                return Ok((id, number));
            }
        }
        Err(Error::Db("could not allocate an account number".into()))
    }

    pub async fn account_by_number(&self, digits: &str) -> Result<String> {
        let key = self.cache_key(digits);
        let cached = {
            let m = self.cache.lock().unwrap();
            m.get(&key)
                .filter(|(_, at)| at.elapsed() < CACHE_TTL)
                .map(|(id, _)| id.clone())
        };
        if let Some(id) = cached {
            // Still there? (deleted accounts drop out of the cache, but be sure.)
            let c = self.pool.get().await?;
            if c.query_opt(
                "UPDATE accounts SET active_on = CURRENT_DATE WHERE id = $1 RETURNING id",
                &[&id],
            )
            .await?
            .is_some()
            {
                return Ok(id);
            }
        }
        let hash = self.number_hash(digits).await?;
        let c = self.pool.get().await?;
        let row = c
            .query_opt(
                "UPDATE accounts SET active_on = CURRENT_DATE WHERE number_hash = $1 RETURNING id",
                &[&hash],
            )
            .await?;
        let id: String = row.map(|r| r.get(0)).ok_or(Error::Unauthorized)?;
        let mut m = self.cache.lock().unwrap();
        if m.len() > 10_000 {
            m.retain(|_, (_, at)| at.elapsed() < CACHE_TTL);
            if m.len() > 10_000 {
                m.clear();
            }
        }
        m.insert(key, (id.clone(), Instant::now()));
        Ok(id)
    }

    pub async fn account_exists(&self, id: &str) -> Result<bool> {
        let c = self.pool.get().await?;
        Ok(c.query_opt("SELECT 1 FROM accounts WHERE id = $1", &[&id])
            .await?
            .is_some())
    }

    /// Look up or create the billing account linked to an external OAuth subject.
    /// Returns `(account_id, created)`. Only `HMAC(pepper, "oauth:" + subject)` is stored.
    pub async fn account_for_oauth(&self, subject: &str) -> Result<(String, bool)> {
        let subject_hash = ids::hmac_bytes(&self.pepper, &[b"oauth:", subject.as_bytes()]);
        let c = self.pool.get().await?;
        if let Some(row) = c
            .query_opt(
                "SELECT account_id FROM oauth_links WHERE subject_hash = $1",
                &[&subject_hash],
            )
            .await?
        {
            let id: String = row.get(0);
            c.execute(
                "UPDATE accounts SET active_on = CURRENT_DATE WHERE id = $1 AND active_on <> CURRENT_DATE",
                &[&id],
            )
            .await?;
            return Ok((id, false));
        }

        let (id, _) = self.create_account().await?;
        let n = c
            .execute(
                "INSERT INTO oauth_links (subject_hash, account_id) VALUES ($1, $2) ON CONFLICT (subject_hash) DO NOTHING",
                &[&subject_hash, &id],
            )
            .await?;
        if n == 1 {
            return Ok((id, true));
        }
        // Concurrent first login for the same OAuth subject won the race.
        let existing: String = c
            .query_one(
                "SELECT account_id FROM oauth_links WHERE subject_hash = $1",
                &[&subject_hash],
            )
            .await?
            .get(0);
        let _ = c
            .execute("DELETE FROM accounts WHERE id = $1", &[&id])
            .await;
        Ok((existing, false))
    }

    /// Resolve a credential for `service`. API keys must be scoped for it (or unscoped).
    #[cfg(test)]
    pub async fn resolve(&self, cred: &Credential, service: &str) -> Result<String> {
        self.resolve_key(cred, service).await.map(|(a, _)| a)
    }

    /// Like `resolve`, plus the API key's id (None for an account number), so that
    /// spending can be counted against the key's own limit.
    pub async fn resolve_key(
        &self,
        cred: &Credential,
        service: &str,
    ) -> Result<(String, Option<String>)> {
        match cred {
            Credential::Account(d) => Ok((self.account_by_number(d).await?, None)),
            Credential::ApiKey(k) => {
                let c = self.pool.get().await?;
                let row = c
                    .query_opt(
                        "SELECT account_id, services, id,
                                expires_on IS NOT NULL AND expires_on < CURRENT_DATE
                         FROM api_keys WHERE key_hash = $1",
                        &[&ids::sha256(k.as_bytes())],
                    )
                    .await?
                    .ok_or(Error::Unauthorized)?;
                let account: String = row.get(0);
                let services: Vec<String> = row.get(1);
                let key_id: String = row.get(2);
                let expired: bool = row.get(3);
                if expired {
                    return Err(Error::Unauthorized);
                }
                if !services.is_empty() && !services.iter().any(|s| s == service) {
                    return Err(Error::Forbidden);
                }
                c.execute(
                    "UPDATE accounts SET active_on = CURRENT_DATE WHERE id = $1 AND active_on <> CURRENT_DATE",
                    &[&account],
                )
                .await?;
                c.execute(
                    "UPDATE api_keys SET last_used_on = CURRENT_DATE
                     WHERE id = $1 AND last_used_on IS DISTINCT FROM CURRENT_DATE",
                    &[&key_id],
                )
                .await?;
                Ok((account, Some(key_id)))
            }
        }
    }

    #[cfg(test)]
    pub async fn create_api_key(
        &self,
        account_id: &str,
        label: &str,
        services: &[String],
    ) -> Result<(String, String)> {
        self.create_limited_key(account_id, label, services, None).await
    }

    /// A key that may spend at most `limit` micro-USD in total (None = no limit).
    pub async fn create_limited_key(
        &self,
        account_id: &str,
        label: &str,
        services: &[String],
        limit: Option<i64>,
    ) -> Result<(String, String)> {
        self.create_key(
            account_id,
            &KeySpec {
                label: label.into(),
                services: services.to_vec(),
                limit,
                ..Default::default()
            },
        )
        .await
    }

    pub async fn create_key(&self, account_id: &str, spec: &KeySpec) -> Result<(String, String)> {
        if spec.limit.is_some_and(|l| l < 0) {
            return Err(Error::BadRequest("limit must not be negative".into()));
        }
        let c = self.pool.get().await?;
        let count: i64 = c
            .query_one(
                "SELECT COUNT(*) FROM api_keys WHERE account_id = $1",
                &[&account_id],
            )
            .await?
            .get(0);
        if count >= 50 {
            return Err(Error::BadRequest("at most 50 keys per account".into()));
        }
        let key = ids::new_api_key();
        let id = ids::random_id("key_");
        c.execute(
            "INSERT INTO api_keys (id, account_id, key_hash, label, services, limit_micros, app, app_origin, expires_on)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::TEXT::DATE)",
            &[
                &id,
                &account_id,
                &ids::sha256(key.as_bytes()),
                &spec.label,
                &spec.services,
                &spec.limit,
                &spec.app,
                &spec.app_origin,
                &spec.expires_on,
            ],
        )
        .await?;
        Ok((id, key))
    }

    /// Connect a registered app: a new key marked with the app and the site it was
    /// handed to, and the account's older keys for that app removed (a key is shown
    /// only once, so a site that lost its key gets a new one instead). Keys from before
    /// the `app` column carry the app id as their label. Returns (id, key, replaced).
    pub async fn connect_app_key(
        &self,
        account_id: &str,
        app_id: &str,
        origin: &str,
        services: &[String],
        limit: Option<i64>,
    ) -> Result<(String, String, u64)> {
        let (id, key) = self
            .create_key(
                account_id,
                &KeySpec {
                    label: app_id.into(),
                    services: services.to_vec(),
                    limit,
                    app: Some(app_id.into()),
                    app_origin: Some(origin.into()),
                    expires_on: None,
                },
            )
            .await?;
        let c = self.pool.get().await?;
        let replaced = c
            .execute(
                "DELETE FROM api_keys WHERE account_id = $1 AND id <> $3
                 AND (app = $2 OR (app IS NULL AND label = $2))",
                &[&account_id, &app_id, &id],
            )
            .await?;
        Ok((id, key, replaced))
    }

    /// Keys made by Connect before the `app` column existed carry the app id as their
    /// label: mark them as that app's. Returns how many keys changed.
    pub async fn backfill_app_keys(&self, app_ids: &[String]) -> Result<u64> {
        let c = self.pool.get().await?;
        Ok(c.execute(
            "UPDATE api_keys SET app = label WHERE app IS NULL AND label = ANY($1)",
            &[&app_ids],
        )
        .await?)
    }

    pub async fn update_api_key(&self, account_id: &str, key_id: &str, u: &KeyUpdate) -> Result<()> {
        if u.limit.flatten().is_some_and(|l| l < 0) {
            return Err(Error::BadRequest("limit must not be negative".into()));
        }
        let c = self.pool.get().await?;
        let n = c
            .execute(
                "UPDATE api_keys SET
                    label = COALESCE($3, label),
                    limit_micros = CASE WHEN $4 THEN $5 ELSE limit_micros END,
                    expires_on = CASE WHEN $6 THEN $7::TEXT::DATE ELSE expires_on END
                 WHERE id = $1 AND account_id = $2",
                &[
                    &key_id,
                    &account_id,
                    &u.label,
                    &u.limit.is_some(),
                    &u.limit.flatten(),
                    &u.expires_on.is_some(),
                    &u.expires_on.clone().flatten(),
                ],
            )
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Hourly spending of an account over the last `days` days, per service and key.
    /// Net of holds: a hold and its capture together count what was charged.
    pub async fn usage(&self, account_id: &str, days: i64) -> Result<Vec<UsageRow>> {
        let c = self.pool.get().await?;
        Ok(c.query(
            "SELECT EXTRACT(EPOCH FROM e.at)::BIGINT, e.service, e.key_id, (-SUM(p.amount))::BIGINT
             FROM postings p JOIN entries e ON e.id = p.entry_id
             WHERE p.account = $1 AND e.service IS NOT NULL
               AND e.at >= date_trunc('day', now()) - make_interval(days => $2::BIGINT::INT)
             GROUP BY 1, 2, 3 HAVING SUM(p.amount) <> 0
             ORDER BY 1 LIMIT 5000",
            &[&wallet(account_id), &days],
        )
        .await?
        .into_iter()
        .map(|r| UsageRow {
            hour: r.get(0),
            service: r.get(1),
            key_id: r.get(2),
            micros: r.get(3),
        })
        .collect())
    }

    pub async fn list_api_keys(&self, account_id: &str) -> Result<Vec<ApiKeyInfo>> {
        let c = self.pool.get().await?;
        Ok(c
            .query(
                "SELECT id, label, services, created_on::TEXT, limit_micros, spent_micros,
                        app, app_origin, last_used_on::TEXT, expires_on::TEXT
                 FROM api_keys WHERE account_id = $1 ORDER BY created_on, id",
                &[&account_id],
            )
            .await?
            .into_iter()
            .map(|r| ApiKeyInfo {
                id: r.get(0),
                label: r.get(1),
                services: r.get(2),
                created_on: r.get(3),
                limit_micros: r.get(4),
                spent_micros: r.get(5),
                app: r.get(6),
                app_origin: r.get(7),
                last_used_on: r.get(8),
                expires_on: r.get(9),
            })
            .collect())
    }

    pub async fn delete_api_key(&self, account_id: &str, key_id: &str) -> Result<()> {
        let c = self.pool.get().await?;
        let n = c
            .execute(
                "DELETE FROM api_keys WHERE id = $1 AND account_id = $2",
                &[&key_id, &account_id],
            )
            .await?;
        if n == 0 { Err(Error::NotFound) } else { Ok(()) }
    }

    /// Deletes the account and everything linked to it. Remaining credit is forfeited
    /// (there is nobody left to pay it back to).
    pub async fn delete_account(&self, account_id: &str) -> Result<i64> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        tx.query_opt(
            "SELECT 1 FROM accounts WHERE id = $1 FOR UPDATE",
            &[&account_id],
        )
        .await?
        .ok_or(Error::NotFound)?;
        let w = Self::balance_of(&tx, account_id).await?;
        let h: i64 = tx
            .query_one(
                "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM holds WHERE account_id = $1",
                &[&account_id],
            )
            .await?
            .get(0);
        if w + h > 0 {
            Self::post(
                &tx,
                "forfeit",
                None,
                &[
                    (wallet(account_id), -w),
                    ("holds".into(), -h),
                    ("revenue:forfeited".into(), w + h),
                ],
            )
            .await?;
        }
        tx.execute(
            "DELETE FROM balances WHERE account = $1",
            &[&wallet(account_id)],
        )
        .await?;
        tx.execute("DELETE FROM accounts WHERE id = $1", &[&account_id])
            .await?;
        tx.commit().await?;
        self.cache
            .lock()
            .unwrap()
            .retain(|_, (id, _)| id != account_id);
        Ok(w + h)
    }

    // ── spending (the internal service API) ──────────────────────────────────────

    #[cfg(test)]
    pub async fn hold(
        &self,
        account_id: &str,
        service: &str,
        amount: i64,
        ttl_secs: i64,
    ) -> Result<Hold> {
        self.hold_for(account_id, None, service, amount, ttl_secs)
            .await
    }

    /// Fails with `KeyLimit` when the key's limit cannot cover what it has spent,
    /// what it holds now and `amount`. Locks the key row until the transaction ends,
    /// so concurrent requests on one key cannot overspend its limit.
    async fn check_key_limit<C: GenericClient>(c: &C, key_id: &str, amount: i64) -> Result<()> {
        let Some(row) = c
            .query_opt(
                "SELECT limit_micros, spent_micros FROM api_keys WHERE id = $1 FOR UPDATE",
                &[&key_id],
            )
            .await?
        else {
            return Err(Error::Unauthorized);
        };
        let (limit, spent): (Option<i64>, i64) = (row.get(0), row.get(1));
        let Some(limit) = limit else { return Ok(()) };
        let held: i64 = c
            .query_one(
                "SELECT COALESCE(SUM(amount), 0)::BIGINT FROM holds WHERE key_id = $1",
                &[&key_id],
            )
            .await?
            .get(0);
        if spent + held + amount > limit {
            return Err(Error::KeyLimit { limit, spent });
        }
        Ok(())
    }

    pub async fn hold_for(
        &self,
        account_id: &str,
        key_id: Option<&str>,
        service: &str,
        amount: i64,
        ttl_secs: i64,
    ) -> Result<Hold> {
        if amount <= 0 {
            return Err(Error::BadRequest("amount must be positive".into()));
        }
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        if let Some(k) = key_id {
            Self::check_key_limit(&tx, k, amount).await?;
        }
        let id = ids::random_id("hold_");
        let r = Self::post_for_key(
            &tx,
            "hold",
            Some(service),
            key_id,
            &[(wallet(account_id), -amount), ("holds".into(), amount)],
        )
        .await;
        if let Err(e) = r {
            if is_check_violation(&e) {
                // Same connection: asking the pool for a second one here could deadlock.
                tx.rollback().await?;
                return Err(Error::InsufficientFunds {
                    balance: Self::balance_of(&c, account_id).await?,
                });
            }
            return Err(e.into());
        }
        tx.execute(
            "INSERT INTO holds (id, account_id, service, amount, expires_at, key_id)
             VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5::BIGINT::DOUBLE PRECISION), $6)",
            &[&id, &account_id, &service, &amount, &ttl_secs, &key_id],
        )
        .await?;
        let balance = Self::balance_of(&tx, account_id).await?;
        tx.commit().await?;
        Ok(Hold {
            id,
            account_id: account_id.into(),
            amount,
            balance,
        })
    }

    /// Charge `used` (capped at the held amount) and return the rest. `used = 0` releases.
    /// Returns (charged, new balance).
    pub async fn capture(&self, hold_id: &str, service: &str, used: i64) -> Result<(i64, i64)> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        let row = tx
            .query_opt(
                "DELETE FROM holds WHERE id = $1 AND service = $2 RETURNING account_id, amount, key_id",
                &[&hold_id, &service],
            )
            .await?
            .ok_or(Error::NotFound)?;
        let (account_id, held, key_id): (String, i64, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        let charged = used.clamp(0, held);
        if let Some(k) = key_id.as_deref().filter(|_| charged > 0) {
            tx.execute(
                "UPDATE api_keys SET spent_micros = spent_micros + $2 WHERE id = $1",
                &[&k, &charged],
            )
            .await?;
        }
        Self::post_for_key(
            &tx,
            if charged == 0 { "release" } else { "capture" },
            Some(service),
            key_id.as_deref(),
            &[
                ("holds".into(), -held),
                (format!("revenue:{service}"), charged),
                (wallet(&account_id), held - charged),
            ],
        )
        .await?;
        let balance = Self::balance_of(&tx, &account_id).await?;
        tx.commit().await?;
        Ok((charged, balance))
    }

    /// One-shot purchase (a game extra, a day of VPN, ...). Returns the new balance.
    #[cfg(test)]
    pub async fn charge(&self, account_id: &str, service: &str, amount: i64) -> Result<i64> {
        self.charge_for(account_id, None, service, amount).await
    }

    pub async fn charge_for(
        &self,
        account_id: &str,
        key_id: Option<&str>,
        service: &str,
        amount: i64,
    ) -> Result<i64> {
        if amount <= 0 {
            return Err(Error::BadRequest("amount must be positive".into()));
        }
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        if let Some(k) = key_id {
            Self::check_key_limit(&tx, k, amount).await?;
            tx.execute(
                "UPDATE api_keys SET spent_micros = spent_micros + $2 WHERE id = $1",
                &[&k, &amount],
            )
            .await?;
        }
        let r = Self::post_for_key(
            &tx,
            "charge",
            Some(service),
            key_id,
            &[
                (wallet(account_id), -amount),
                (format!("revenue:{service}"), amount),
            ],
        )
        .await;
        if let Err(e) = r {
            if is_check_violation(&e) {
                // Same connection: asking the pool for a second one here could deadlock.
                tx.rollback().await?;
                return Err(Error::InsufficientFunds {
                    balance: Self::balance_of(&c, account_id).await?,
                });
            }
            return Err(e.into());
        }
        let balance = Self::balance_of(&tx, account_id).await?;
        tx.commit().await?;
        Ok(balance)
    }

    pub async fn grant(&self, account_id: &str, amount: i64) -> Result<i64> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        Self::post(
            &tx,
            "grant",
            None,
            &[
                ("expense:grants".into(), -amount),
                (wallet(account_id), amount),
            ],
        )
        .await
        .map_err(|e| {
            if is_check_violation(&e) {
                Error::BadRequest("would make the balance negative".into())
            } else {
                e.into()
            }
        })?;
        let b = Self::balance_of(&tx, account_id).await?;
        tx.commit().await?;
        Ok(b)
    }

    // ── payments ────────────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub async fn insert_payment(
        &self,
        id: &str,
        account_id: &str,
        provider: &str,
        external_id: &str,
        amount_micros: i64,
        checkout_url: Option<&str>,
        app: Option<&str>,
        expires_at: i64,
    ) -> Result<()> {
        let c = self.pool.get().await?;
        c.execute(
            "INSERT INTO payments (id, account_id, provider, external_id, amount_micros, checkout_url, app, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::BIGINT))",
            &[&id, &account_id, &provider, &external_id, &amount_micros, &checkout_url, &app, &expires_at],
        )
        .await?;
        Ok(())
    }

    fn payment_row(r: &tokio_postgres::Row) -> Payment {
        Payment {
            id: r.get(0),
            provider: r.get(1),
            amount_micros: r.get(2),
            status: r.get(3),
            checkout_url: r.get(4),
            app: r.get(5),
            created_at: r.get(6),
            expires_at: r.get(7),
        }
    }
    const PAYMENT_COLS: &'static str = "id, provider, amount_micros, status, checkout_url, app, \
        EXTRACT(EPOCH FROM created_at)::BIGINT, EXTRACT(EPOCH FROM expires_at)::BIGINT";

    pub async fn payment(&self, account_id: &str, id: &str) -> Result<Payment> {
        let c = self.pool.get().await?;
        let r = c
            .query_opt(
                &format!(
                    "SELECT {} FROM payments WHERE id = $1 AND account_id = $2",
                    Self::PAYMENT_COLS
                ),
                &[&id, &account_id],
            )
            .await?
            .ok_or(Error::NotFound)?;
        Ok(Self::payment_row(&r))
    }

    pub async fn payment_external(&self, id: &str) -> Result<(String, String)> {
        let c = self.pool.get().await?;
        let r = c
            .query_opt(
                "SELECT provider, external_id FROM payments WHERE id = $1",
                &[&id],
            )
            .await?
            .ok_or(Error::NotFound)?;
        Ok((r.get(0), r.get(1)))
    }

    pub async fn list_payments(&self, account_id: &str) -> Result<Vec<Payment>> {
        let c = self.pool.get().await?;
        Ok(c.query(
            &format!(
                "SELECT {} FROM payments WHERE account_id = $1 ORDER BY created_at DESC LIMIT 20",
                Self::PAYMENT_COLS
            ),
            &[&account_id],
        )
        .await?
        .iter()
        .map(Self::payment_row)
        .collect())
    }

    /// Payments to ask the provider about: every pending one and, with `late`, those
    /// that expired in the last 48 hours, because a payment can still arrive (and must
    /// still be credited) after its invoice expired.
    pub async fn pending_payments(&self, late: bool) -> Result<Vec<PendingPayment>> {
        let c = self.pool.get().await?;
        Ok(c.query(
            "SELECT id, provider, external_id, expires_at < now() - interval '1 hour'
                 FROM payments
                 WHERE status = 'pending'
                    OR ($1 AND status = 'expired' AND expires_at > now() - interval '48 hours')
                 ORDER BY created_at LIMIT 500",
            &[&late],
        )
        .await?
        .into_iter()
        .map(|r| PendingPayment {
            id: r.get(0),
            provider: r.get(1),
            external_id: r.get(2),
            expired: r.get(3),
        })
        .collect())
    }

    /// Flip pending → settled and credit the wallet, atomically. Idempotent: a second
    /// call (webhook racing the poller) is a no-op and returns `Ok(None)`. Returns
    /// `Ok(Some(app))` on the transition so metrics can credit the originating app.
    pub async fn settle_payment(&self, provider: &str, external_id: &str) -> Result<Option<Option<String>>> {
        let mut c = self.pool.get().await?;
        let tx = c.transaction().await?;
        let Some(row) = tx
            .query_opt(
                "UPDATE payments SET status = 'settled', settled_at = now()
                 WHERE provider = $1 AND external_id = $2 AND status IN ('pending', 'expired')
                 RETURNING account_id, amount_micros, app",
                &[&provider, &external_id],
            )
            .await?
        else {
            return Ok(None);
        };
        let (account_id, amount, app): (String, i64, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        Self::post(
            &tx,
            "topup",
            None,
            &[
                (format!("asset:{provider}"), -amount),
                (wallet(&account_id), amount),
            ],
        )
        .await?;
        tx.commit().await?;
        Ok(Some(app))
    }

    pub async fn expire_payment(&self, provider: &str, external_id: &str) -> Result<()> {
        let c = self.pool.get().await?;
        c.execute(
            "UPDATE payments SET status = 'expired' WHERE provider = $1 AND external_id = $2 AND status = 'pending'",
            &[&provider, &external_id],
        )
        .await?;
        Ok(())
    }

    /// Returns false when this webhook delivery was already processed.
    pub async fn first_delivery(&self, provider: &str, event_id: &str) -> Result<bool> {
        let c = self.pool.get().await?;
        Ok(c.execute(
            "INSERT INTO webhook_events (provider, event_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            &[&provider, &event_id],
        )
        .await?
            == 1)
    }

    // ── housekeeping ────────────────────────────────────────────────────────────

    /// Releases holds whose service never captured them (crash, timeout).
    pub async fn release_expired_holds(&self) -> Result<u64> {
        let ids: Vec<(String, String)> = {
            let c = self.pool.get().await?;
            c.query(
                "SELECT id, service FROM holds WHERE expires_at < now() LIMIT 500",
                &[],
            )
            .await?
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
        };
        let mut n = 0;
        for (id, svc) in ids {
            if self.capture(&id, &svc, 0).await.is_ok() {
                n += 1;
            }
        }
        Ok(n)
    }

    /// The privacy retention jobs. Returns a short report for the log.
    pub async fn retention(
        &self,
        payment_days: i64,
        ledger_days: i64,
        inactive_days: i64,
    ) -> Result<String> {
        let mut c = self.pool.get().await?;
        let payments = c
            .execute(
                "DELETE FROM payments WHERE status <> 'pending'
                 AND created_at < now() - make_interval(days => $1::BIGINT::INT)",
                &[&payment_days],
            )
            .await?;
        let webhooks = c
            .execute(
                "DELETE FROM webhook_events WHERE received_at < now() - interval '7 days'",
                &[],
            )
            .await?;
        // Fold old entries into one per run: every entry sums to zero, so the per-account
        // sums of a set of entries also sum to zero and balances do not move.
        let tx = c.transaction().await?;
        let cutoff = "now() - make_interval(days => $1::BIGINT::INT)";
        let old: i64 = tx
            .query_one(
                &format!(
                    "SELECT COUNT(*) FROM entries WHERE at < {cutoff} AND kind <> 'compacted'"
                ),
                &[&ledger_days],
            )
            .await?
            .get(0);
        let mut compacted = 0;
        if old > 0 {
            let id: i64 = tx
                .query_one(
                    &format!("INSERT INTO entries (kind, at) VALUES ('compacted', date_trunc('day', {cutoff})) RETURNING id"),
                    &[&ledger_days],
                )
                .await?
                .get(0);
            tx.execute(
                &format!(
                    "INSERT INTO postings (entry_id, account, amount)
                     SELECT $2, p.account, SUM(p.amount)::BIGINT FROM postings p JOIN entries e ON e.id = p.entry_id
                     WHERE e.at < {cutoff} AND e.id <> $2 GROUP BY p.account HAVING SUM(p.amount) <> 0"
                ),
                &[&ledger_days, &id],
            )
            .await?;
            compacted = tx
                .execute(
                    &format!("DELETE FROM entries WHERE at < {cutoff} AND id <> $2"),
                    &[&ledger_days, &id],
                )
                .await?;
        }
        tx.commit().await?;
        // Forget accounts nobody uses and that hold no money.
        let gone = c
            .query(
                "SELECT a.id FROM accounts a
                 LEFT JOIN balances b ON b.account = 'wallet:' || a.id
                 WHERE a.active_on < CURRENT_DATE - $1::BIGINT::INT
                   AND COALESCE(b.amount, 0) = 0
                   AND NOT EXISTS (SELECT 1 FROM holds h WHERE h.account_id = a.id)
                   AND NOT EXISTS (SELECT 1 FROM payments p WHERE p.account_id = a.id AND p.status = 'pending')
                 LIMIT 1000",
                &[&inactive_days],
            )
            .await?;
        drop(c);
        let mut purged = 0;
        for r in gone {
            let id: String = r.get(0);
            if self.delete_account(&id).await.is_ok() {
                purged += 1;
            }
        }
        Ok(format!(
            "retention: {payments} payments, {webhooks} webhook ids, {compacted} ledger entries compacted, {purged} inactive accounts"
        ))
    }
}

/// Integration tests against a real PostgreSQL. Skipped unless
/// BILLING_TEST_DATABASE_URL is set (CI runs them with a postgres service container).
/// Each test works in its own throwaway schema.
#[cfg(test)]
pub mod pg_tests {
    use super::*;

    pub async fn test_db() -> Option<Db> {
        let url = std::env::var("BILLING_TEST_DATABASE_URL").ok()?;
        let schema = ids::random_id("t_");
        let admin = Db::connect(&url, 1, b"pepper-pepper-pepper-pepper-pepper".to_vec())
            .await
            .unwrap();
        admin
            .pool
            .get()
            .await
            .unwrap()
            .batch_execute(&format!("CREATE SCHEMA {schema}"))
            .await
            .unwrap();
        let sep = if url.contains('?') { '&' } else { '?' };
        let db = Db::connect(
            &format!("{url}{sep}options=-csearch_path%3D{schema}"),
            4,
            b"pepper-pepper-pepper-pepper-pepper".to_vec(),
        )
        .await
        .unwrap();
        db.migrate().await.unwrap();
        db.migrate().await.unwrap(); // idempotent
        Some(db)
    }

    macro_rules! db_or_skip {
        () => {
            match test_db().await {
                Some(d) => d,
                None => {
                    eprintln!("BILLING_TEST_DATABASE_URL not set; skipping");
                    return;
                }
            }
        };
    }

    #[tokio::test]
    async fn accounts_keys_and_scopes() {
        let db = db_or_skip!();
        let (id, number) = db.create_account().await.unwrap();
        assert_eq!(db.account_by_number(&number).await.unwrap(), id);
        assert!(matches!(
            db.account_by_number("1111222233334444").await,
            Err(Error::Unauthorized)
        ));
        // The number itself is not stored anywhere.
        let c = db.pool.get().await.unwrap();
        let dump: String = c
            .query_one(
                "SELECT string_agg(encode(number_hash, 'hex') || id, ',') FROM accounts",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        assert!(!dump.contains(&number));

        let (_, any) = db.create_api_key(&id, "all", &[]).await.unwrap();
        let (kid, llm) = db
            .create_api_key(&id, "llm only", &["llm".into()])
            .await
            .unwrap();
        let any = Credential::ApiKey(any);
        let llm = Credential::ApiKey(llm);
        assert_eq!(db.resolve(&any, "game").await.unwrap(), id);
        assert_eq!(db.resolve(&llm, "llm").await.unwrap(), id);
        assert!(matches!(
            db.resolve(&llm, "game").await,
            Err(Error::Forbidden)
        ));
        assert_eq!(
            db.resolve(&Credential::Account(number), "vpn")
                .await
                .unwrap(),
            id
        );
        assert_eq!(db.list_api_keys(&id).await.unwrap().len(), 2);
        db.delete_api_key(&id, &kid).await.unwrap();
        assert!(matches!(
            db.resolve(&llm, "llm").await,
            Err(Error::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn holds_captures_and_overspend() {
        let db = db_or_skip!();
        let (id, _) = db.create_account().await.unwrap();
        assert!(matches!(
            db.hold(&id, "llm", 10, 60).await,
            Err(Error::InsufficientFunds { balance: 0 })
        ));
        db.grant(&id, 1_000).await.unwrap();
        let h = db.hold(&id, "llm", 600, 60).await.unwrap();
        assert_eq!(h.balance, 400);
        assert!(matches!(
            db.hold(&id, "llm", 500, 60).await,
            Err(Error::InsufficientFunds { balance: 400 })
        ));
        // Capture is capped at the hold and only by the owning service.
        assert!(matches!(
            db.capture(&h.id, "game", 1).await,
            Err(Error::NotFound)
        ));
        assert_eq!(db.capture(&h.id, "llm", 10_000).await.unwrap(), (600, 400));
        assert!(matches!(
            db.capture(&h.id, "llm", 1).await,
            Err(Error::NotFound)
        ));
        let h = db.hold(&id, "llm", 300, 60).await.unwrap();
        assert_eq!(db.capture(&h.id, "llm", 120).await.unwrap(), (120, 280));
        assert_eq!(db.charge(&id, "game", 80).await.unwrap(), 200);
        assert!(matches!(
            db.charge(&id, "game", 201).await,
            Err(Error::InsufficientFunds { balance: 200 })
        ));
        assert_eq!(db.trial_balance().await.unwrap(), 0);

        // Concurrent holds can never overspend.
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..20 {
            let (db, id) = (db.clone(), id.clone());
            set.spawn(async move { db.hold(&id, "llm", 30, 60).await.is_ok() });
        }
        let mut ok = 0;
        while let Some(r) = set.join_next().await {
            ok += r.unwrap() as i32;
        }
        assert_eq!(ok, 6);
        assert_eq!(db.balance(&id).await.unwrap(), 20);

        // Expired holds are released.
        db.pool
            .get()
            .await
            .unwrap()
            .execute(
                "UPDATE holds SET expires_at = now() - interval '1 minute'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(db.release_expired_holds().await.unwrap(), 6);
        assert_eq!(db.balance(&id).await.unwrap(), 200);
        assert_eq!(db.trial_balance().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn key_limits_and_app_keys() {
        let db = db_or_skip!();
        let (id, _) = db.create_account().await.unwrap();
        db.grant(&id, 10_000).await.unwrap();

        // "Free models only": a limit of 0 refuses any paid hold or charge.
        let (free_id, free) = db
            .create_limited_key(&id, "free", &[], Some(0))
            .await
            .unwrap();
        let (acct, kid) = db
            .resolve_key(&Credential::ApiKey(free), "llm")
            .await
            .unwrap();
        assert_eq!((acct.as_str(), kid.as_deref()), (id.as_str(), Some(free_id.as_str())));
        assert!(matches!(
            db.hold_for(&id, Some(&free_id), "llm", 1, 60).await,
            Err(Error::KeyLimit { limit: 0, spent: 0 })
        ));
        assert!(matches!(
            db.charge_for(&id, Some(&free_id), "game", 1).await,
            Err(Error::KeyLimit { limit: 0, spent: 0 })
        ));

        // A $-limit counts open holds and captured spend; the wallet is untouched by refusals.
        let (kid, _) = db
            .create_limited_key(&id, "capped", &[], Some(1_000))
            .await
            .unwrap();
        let h = db.hold_for(&id, Some(&kid), "llm", 600, 60).await.unwrap();
        assert!(matches!(
            db.hold_for(&id, Some(&kid), "llm", 500, 60).await,
            Err(Error::KeyLimit { limit: 1_000, spent: 0 })
        ));
        assert_eq!(db.capture(&h.id, "llm", 250).await.unwrap(), (250, 9_750));
        assert_eq!(db.charge_for(&id, Some(&kid), "game", 700).await.unwrap(), 9_050);
        assert!(matches!(
            db.charge_for(&id, Some(&kid), "game", 51).await,
            Err(Error::KeyLimit { limit: 1_000, spent: 950 })
        ));
        // Releasing a hold spends nothing.
        let h = db.hold_for(&id, Some(&kid), "llm", 50, 60).await.unwrap();
        db.capture(&h.id, "llm", 0).await.unwrap();
        let keys = db.list_api_keys(&id).await.unwrap();
        let capped = keys.iter().find(|k| k.id == kid).unwrap();
        assert_eq!((capped.limit_micros, capped.spent_micros), (Some(1_000), 950));
        assert_eq!(db.balance(&id).await.unwrap(), 9_050);
        assert_eq!(db.trial_balance().await.unwrap(), 0);

        // Concurrent holds on one key never pass its limit.
        let (kid2, _) = db
            .create_limited_key(&id, "race", &[], Some(100))
            .await
            .unwrap();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..10 {
            let (db, id, k) = (db.clone(), id.clone(), kid2.clone());
            set.spawn(async move { db.hold_for(&id, Some(&k), "llm", 30, 60).await.is_ok() });
        }
        let mut ok = 0;
        while let Some(r) = set.join_next().await {
            ok += r.unwrap() as i32;
        }
        assert_eq!(ok, 3);

        // Reconnecting an app replaces its earlier key, and leaves other keys alone.
        let (a1, k1, _) = db
            .connect_app_key(&id, "portfolio", "https://me.packetwraith.site", &["llm".into()], Some(0))
            .await
            .unwrap();
        let (a2, _, replaced) = db
            .connect_app_key(&id, "portfolio", "https://me.packetwraith.site", &["llm".into()], None)
            .await
            .unwrap();
        assert_ne!(a1, a2);
        assert_eq!(replaced, 1);
        assert!(matches!(
            db.resolve(&Credential::ApiKey(k1), "llm").await,
            Err(Error::Unauthorized)
        ));
        let keys = db.list_api_keys(&id).await.unwrap();
        assert_eq!(keys.iter().filter(|k| k.label == "portfolio").count(), 1);
        assert!(keys.iter().any(|k| k.id == kid));
        assert!(db.create_limited_key(&id, "bad", &[], Some(-1)).await.is_err());
    }

    #[tokio::test]
    async fn keys_record_origin_usage_and_expiry() {
        let db = db_or_skip!();
        let (id, _) = db.create_account().await.unwrap();
        db.grant(&id, 10_000_000).await.unwrap();
        // An older Connect key (label = app id, no app column) is marked by the backfill.
        let (old, _) = db.create_limited_key(&id, "news", &[], None).await.unwrap();
        assert_eq!(db.backfill_app_keys(&["news".into()]).await.unwrap(), 1);
        let (kid, key, replaced) = db
            .connect_app_key(&id, "news", "https://news.packetwraith.site", &["news".into(), "llm".into()], None)
            .await
            .unwrap();
        assert_eq!(replaced, 1);
        let (manual, mkey) = db
            .create_key(
                &id,
                &KeySpec { label: "laptop".into(), expires_on: Some("2999-01-01".into()), ..Default::default() },
            )
            .await
            .unwrap();
        let keys = db.list_api_keys(&id).await.unwrap();
        assert!(keys.iter().all(|k| k.id != old));
        let c = keys.iter().find(|k| k.id == kid).unwrap();
        assert_eq!(c.app.as_deref(), Some("news"));
        assert_eq!(c.app_origin.as_deref(), Some("https://news.packetwraith.site"));
        assert!(c.last_used_on.is_none());
        let m = keys.iter().find(|k| k.id == manual).unwrap();
        assert!(m.app.is_none());
        assert_eq!(m.expires_on.as_deref(), Some("2999-01-01"));

        // Spending is recorded per key, net of holds.
        let (_, k) = db.resolve_key(&Credential::ApiKey(key.clone()), "llm").await.unwrap();
        let h = db.hold_for(&id, k.as_deref(), "llm", 500_000, 60).await.unwrap();
        db.capture(&h.id, "llm", 200_000).await.unwrap();
        db.charge_for(&id, k.as_deref(), "news", 100_000).await.unwrap();
        db.charge_for(&id, None, "news", 50_000).await.unwrap();
        let rows = db.usage(&id, 30).await.unwrap();
        let sum = |svc: &str, key: Option<&str>| -> i64 {
            rows.iter()
                .filter(|r| r.service == svc && r.key_id.as_deref() == key)
                .map(|r| r.micros)
                .sum()
        };
        assert_eq!(sum("llm", Some(&kid)), 200_000);
        assert_eq!(sum("news", Some(&kid)), 100_000);
        assert_eq!(sum("news", None), 50_000);
        let keys = db.list_api_keys(&id).await.unwrap();
        assert!(keys.iter().find(|k| k.id == kid).unwrap().last_used_on.is_some());

        // Rename, limit and expire a key; an expired key stops working.
        db.update_api_key(
            &id,
            &manual,
            &KeyUpdate {
                label: Some("desktop".into()),
                limit: Some(Some(1_000_000)),
                expires_on: Some(Some("2000-01-01".into())),
            },
        )
        .await
        .unwrap();
        let m = db.list_api_keys(&id).await.unwrap().into_iter().find(|k| k.id == manual).unwrap();
        assert_eq!((m.label.as_str(), m.limit_micros), ("desktop", Some(1_000_000)));
        assert!(matches!(
            db.resolve(&Credential::ApiKey(mkey.clone()), "llm").await,
            Err(Error::Unauthorized)
        ));
        db.update_api_key(&id, &manual, &KeyUpdate { limit: Some(None), expires_on: Some(None), ..Default::default() })
            .await
            .unwrap();
        assert!(db.resolve(&Credential::ApiKey(mkey), "llm").await.is_ok());
        let (other, _) = db.create_account().await.unwrap();
        assert!(matches!(
            db.update_api_key(&other, &manual, &KeyUpdate::default()).await,
            Err(Error::NotFound)
        ));
        assert_eq!(db.trial_balance().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn late_payment_is_still_credited() {
        let db = db_or_skip!();
        let (id, _) = db.create_account().await.unwrap();
        db.insert_payment(
            "pay_late",
            &id,
            "fake",
            "ext_late",
            2_000_000,
            None,
            None,
            crate::now() - 7200,
        )
        .await
        .unwrap();
        let mine = |v: Vec<PendingPayment>| v.into_iter().find(|p| p.id == "pay_late");
        assert!(
            mine(db.pending_payments(false).await.unwrap())
                .unwrap()
                .expired
        );
        db.expire_payment("fake", "ext_late").await.unwrap();
        assert!(mine(db.pending_payments(false).await.unwrap()).is_none());
        assert!(mine(db.pending_payments(true).await.unwrap()).is_some());
        assert_eq!(db.settle_payment("fake", "ext_late").await.unwrap(), Some(None));
        assert_eq!(db.balance(&id).await.unwrap(), 2_000_000);
        assert!(mine(db.pending_payments(true).await.unwrap()).is_none());
        assert_eq!(db.trial_balance().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn payments_settle_once_and_deletion_forfeits() {
        let db = db_or_skip!();
        let (id, number) = db.create_account().await.unwrap();
        db.insert_payment(
            "pay_1",
            &id,
            "fake",
            "ext1",
            5_000_000,
            Some("https://x"),
            Some("trailgraph"),
            crate::now() + 60,
        )
        .await
        .unwrap();
        assert_eq!(db.pending_payments(false).await.unwrap().len(), 1);
        assert_eq!(
            db.settle_payment("fake", "ext1").await.unwrap(),
            Some(Some("trailgraph".into()))
        );
        assert_eq!(db.settle_payment("fake", "ext1").await.unwrap(), None);
        assert_eq!(db.balance(&id).await.unwrap(), 5_000_000);
        assert_eq!(db.total_liability().await.unwrap(), 5_000_000);
        let p = db.payment(&id, "pay_1").await.unwrap();
        assert_eq!(p.status, "settled");
        assert_eq!(p.app.as_deref(), Some("trailgraph"));
        assert!(db.first_delivery("btcpay", "d1").await.unwrap());
        assert!(!db.first_delivery("btcpay", "d1").await.unwrap());

        let _h = db.hold(&id, "llm", 1_000_000, 60).await.unwrap();
        // Warm the lookup cache, then make sure deletion invalidates it.
        assert_eq!(db.account_by_number(&number).await.unwrap(), id);
        assert_eq!(db.account_by_number(&number).await.unwrap(), id);
        assert_eq!(db.delete_account(&id).await.unwrap(), 5_000_000);
        assert!(matches!(
            db.account_by_number(&number).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            db.payment(&id, "pay_1").await,
            Err(Error::NotFound)
        ));
        assert_eq!(db.trial_balance().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn retention_compacts_without_moving_balances() {
        let db = db_or_skip!();
        let (a, _) = db.create_account().await.unwrap();
        let (b, _) = db.create_account().await.unwrap();
        let (idle, idle_number) = db.create_account().await.unwrap();
        db.grant(&a, 1_000).await.unwrap();
        db.grant(&b, 500).await.unwrap();
        db.charge(&a, "llm", 100).await.unwrap();
        db.charge(&b, "game", 50).await.unwrap();
        db.insert_payment("pay_old", &a, "fake", "old", 10, None, None, crate::now())
            .await
            .unwrap();
        assert_eq!(db.settle_payment("fake", "old").await.unwrap(), Some(None));
        let c = db.pool.get().await.unwrap();
        c.batch_execute(
            "UPDATE entries SET at = now() - interval '200 days';
             UPDATE payments SET created_at = now() - interval '200 days';",
        )
        .await
        .unwrap();
        c.execute(
            "UPDATE accounts SET active_on = CURRENT_DATE - 400 WHERE id = $1",
            &[&idle],
        )
        .await
        .unwrap();
        drop(c);
        db.charge(&a, "llm", 1).await.unwrap(); // a recent entry survives
        let report = db.retention(30, 90, 365).await.unwrap();
        assert!(report.contains("1 payments"), "{report}");
        assert!(report.contains("1 inactive"), "{report}");
        assert_eq!(db.balance(&a).await.unwrap(), 909);
        assert_eq!(db.balance(&b).await.unwrap(), 450);
        assert_eq!(db.trial_balance().await.unwrap(), 0);
        let c = db.pool.get().await.unwrap();
        let kinds: Vec<String> = c
            .query("SELECT kind FROM entries ORDER BY id", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(kinds, vec!["charge", "compacted"]);
        let per_account: i64 = c
            .query_one(
                "SELECT SUM(amount)::BIGINT FROM postings WHERE account = $1",
                &[&wallet(&a)],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(per_account, 909);
        drop(c);
        assert!(matches!(
            db.account_by_number(&idle_number).await,
            Err(Error::Unauthorized)
        ));
    }
}
