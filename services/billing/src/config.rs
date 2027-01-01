//! Configuration from the environment. Secrets come from the `billing` Secret
//! (SOPS-encrypted in Git); everything else from the ConfigMap.

use std::collections::HashMap;

pub struct Config {
    /// Public portal + account API (exposed through Traefik / the tunnel).
    pub listen: String,
    /// Service-to-service API. Never routed publicly; NetworkPolicy limits callers.
    pub internal_listen: String,
    /// PEM files for TLS on the internal port (cert-manager). Unset = plain HTTP
    /// (local development only).
    pub internal_tls: Option<crate::tls::TlsFiles>,
    pub database_url: String,
    pub db_pool_size: usize,
    pub account_pepper: Vec<u8>,
    pub session_key: Vec<u8>,
    /// service name -> bearer token (SERVICE_TOKEN_<NAME>=...).
    pub service_tokens: HashMap<String, String>,
    /// Base URL of the portal, e.g. https://pay.example.com (BTCPay redirect target).
    pub public_url: String,
    pub payment_backend: String,
    pub btcpay_url: Option<String>,
    pub btcpay_store_id: Option<String>,
    pub btcpay_api_key: Option<String>,
    pub btcpay_webhook_secret: Option<String>,
    pub topup_min_cents: i64,
    pub topup_max_cents: i64,
    pub topup_presets: Vec<i64>,
    pub hold_ttl_secs: i64,
    pub session_ttl_secs: i64,
    /// Settled/expired payment records are deleted after this many days (the ledger
    /// keeps the money; nothing links a payment to a person afterwards).
    pub payment_retention_days: i64,
    /// Ledger entries older than this are folded into one compacted entry, so per-call
    /// usage history disappears and only balances survive.
    pub ledger_detail_days: i64,
    /// Accounts with no balance, no holds and no activity for this long are deleted.
    pub inactive_purge_days: i64,
    pub accounts_per_ip_per_hour: u32,
    pub accounts_global_per_hour: u32,
    /// Never mark the session cookie Secure (local testing only). Otherwise it is
    /// Secure whenever the request arrived over HTTPS.
    pub insecure_cookies: bool,
    /// Registered apps allowed to use the Connect popup and branded /topup flow.
    pub apps: crate::apps::AppRegistry,
    /// Enable Traefik ForwardAuth (TinyAuth) login via GET /api/v1/login/oauth.
    pub oauth_enabled: bool,
    /// Header name forwarded by ForwardAuth carrying the unique OAuth subject.
    pub oauth_user_header: String,
    /// What the balance pays for, shown on the account page (SERVICES_JSON).
    pub services: Vec<ServiceInfo>,
    /// Older public host names of the portal (LEGACY_HOSTS, comma-separated). A page
    /// load there is redirected to PUBLIC_URL; the API, webhooks and Connect keep
    /// working there for sites that still use the old address.
    pub legacy_hosts: Vec<String>,
    /// OpenAI-compatible LLM gateway base URL shown in BYOK key help (LLM_API_URL).
    pub llm_api_url: String,
}

/// One entry of the services catalog shown to customers.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
pub struct ServiceInfo {
    pub id: String,
    pub name: String,
    /// Where the customer uses it (https://...). Empty for a service with no site yet.
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub description: String,
    /// available | coming_soon
    #[serde(default = "available")]
    pub status: String,
    /// Key scopes the service uses, for labelling keys ("news", "llm").
    #[serde(default)]
    pub scopes: Vec<String>,
}

fn available() -> String {
    "available".into()
}

pub fn parse_services(raw: &str) -> Result<Vec<ServiceInfo>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(Vec::new());
    }
    let list: Vec<ServiceInfo> =
        serde_json::from_str(t).map_err(|e| format!("SERVICES_JSON: {e}"))?;
    for svc in &list {
        let ok_text = |v: &str, max: usize| v.chars().count() <= max && !v.chars().any(char::is_control);
        if svc.id.is_empty()
            || !ok_text(&svc.id, 40)
            || svc.name.trim().is_empty()
            || !ok_text(&svc.name, 60)
            || !ok_text(&svc.description, 200)
        {
            return Err(format!("SERVICES_JSON: invalid entry {:?}", svc.id));
        }
        if !svc.url.is_empty() && !(svc.url.starts_with("https://") || svc.url.starts_with("http://")) {
            return Err(format!("SERVICES_JSON: url of {:?} must be http(s)", svc.id));
        }
        if !matches!(svc.status.as_str(), "available" | "coming_soon") {
            return Err(format!("SERVICES_JSON: status of {:?} must be available or coming_soon", svc.id));
        }
    }
    Ok(list)
}

fn opt(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v != "REPLACE_ME")
}
fn s(k: &str, d: &str) -> String {
    opt(k).unwrap_or_else(|| d.to_string())
}
fn n<T: std::str::FromStr>(k: &str, d: T) -> T {
    opt(k).and_then(|v| v.parse().ok()).unwrap_or(d)
}
fn b(k: &str, d: bool) -> bool {
    opt(k)
        .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
        .unwrap_or(d)
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let secret = |k: &str| -> Result<Vec<u8>, String> {
            let v = opt(k).ok_or(format!("{k} is required"))?;
            if v.len() < 32 {
                return Err(format!("{k} must be at least 32 characters"));
            }
            Ok(v.into_bytes())
        };
        let mut service_tokens = HashMap::new();
        for (k, v) in std::env::vars() {
            if let Some(name) = k.strip_prefix("SERVICE_TOKEN_") {
                let v = v.trim().to_string();
                if v.len() >= 24 && v != "REPLACE_ME" {
                    service_tokens.insert(name.to_ascii_lowercase().replace('_', "-"), v);
                }
            }
        }
        let cfg = Config {
            listen: s("LISTEN_ADDR", "0.0.0.0:8080"),
            internal_listen: s("INTERNAL_LISTEN_ADDR", "0.0.0.0:8081"),
            internal_tls: opt("INTERNAL_TLS_CERT").map(|cert| crate::tls::TlsFiles {
                cert,
                key: s("INTERNAL_TLS_KEY", "/tls/tls.key"),
                client_ca: opt("INTERNAL_TLS_CLIENT_CA"),
            }),
            database_url: opt("DATABASE_URL").ok_or("DATABASE_URL is required")?,
            db_pool_size: n("DB_POOL_SIZE", 8),
            account_pepper: secret("ACCOUNT_PEPPER")?,
            session_key: secret("SESSION_KEY")?,
            service_tokens,
            public_url: s("PUBLIC_URL", "http://localhost:8080")
                .trim_end_matches('/')
                .to_string(),
            payment_backend: s("PAYMENT_BACKEND", "none"),
            btcpay_url: opt("BTCPAY_URL").map(|u| u.trim_end_matches('/').to_string()),
            btcpay_store_id: opt("BTCPAY_STORE_ID"),
            btcpay_api_key: opt("BTCPAY_API_KEY"),
            btcpay_webhook_secret: opt("BTCPAY_WEBHOOK_SECRET"),
            topup_min_cents: n("TOPUP_MIN_CENTS", 100),
            topup_max_cents: n("TOPUP_MAX_CENTS", 50_000),
            topup_presets: s("TOPUP_PRESETS", "500,1000,2000")
                .split(',')
                .filter_map(|p| p.trim().parse().ok())
                .collect(),
            hold_ttl_secs: n("HOLD_TTL_SECS", 900),
            session_ttl_secs: n("SESSION_TTL_SECS", 7 * 86_400),
            payment_retention_days: n("PAYMENT_RETENTION_DAYS", 30),
            ledger_detail_days: n("LEDGER_DETAIL_DAYS", 90),
            inactive_purge_days: n("INACTIVE_PURGE_DAYS", 365),
            accounts_per_ip_per_hour: n("ACCOUNTS_PER_IP_PER_HOUR", 5),
            accounts_global_per_hour: n("ACCOUNTS_GLOBAL_PER_HOUR", 120),
            insecure_cookies: b("INSECURE_COOKIES", false),
            apps: crate::apps::AppRegistry::parse_json(&s("APPS_JSON", ""))?,
            oauth_enabled: b("OAUTH_ENABLED", false),
            oauth_user_header: s("OAUTH_USER_HEADER", "remote-user").to_ascii_lowercase(),
            services: parse_services(&s("SERVICES_JSON", ""))?,
            legacy_hosts: s("LEGACY_HOSTS", "")
                .split(',')
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect(),
            llm_api_url: s("LLM_API_URL", "https://llm.packetwraith.site/v1")
                .trim_end_matches('/')
                .to_string(),
        };
        if cfg.payment_backend == "fake" && cfg.public_url.starts_with("https://") {
            eprintln!(
                "warning: PAYMENT_BACKEND=fake hands out free credit; never expose it publicly"
            );
        }
        Ok(cfg)
    }
}
