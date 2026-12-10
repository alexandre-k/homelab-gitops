//! Configuration from environment variables (ConfigMap + SOPS Secret via envFrom).
//! Every knob has a safe default: billing backends, search backends and fiat
//! adapters are off until their credentials are present.

use std::env;

fn s(k: &str, d: &str) -> String {
    env::var(k)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| d.to_string())
}
fn opt(k: &str) -> Option<String> {
    env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v != "REPLACE_ME")
}
fn b(k: &str, d: bool) -> bool {
    match env::var(k).ok().as_deref().map(str::trim) {
        Some("1" | "true" | "TRUE" | "yes" | "on") => true,
        Some("0" | "false" | "FALSE" | "no" | "off") => false,
        _ => d,
    }
}
fn n<T: std::str::FromStr>(k: &str, d: T) -> T {
    env::var(k)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(d)
}
fn list(k: &str, d: &str) -> Vec<String> {
    s(k, d)
        .split(',')
        .map(|x| x.trim().to_ascii_lowercase())
        .filter(|x| !x.is_empty())
        .collect()
}

#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    pub db_path: String,
    pub public_base_url: String,

    // LLM (llama-swap, OpenAI-compatible)
    pub llm_base_url: String,
    pub llm_api_key: Option<String>,
    pub default_model: String,
    pub llm_timeout_secs: u64,
    pub max_concurrent_research: usize,

    // Search
    pub search_backends: Vec<String>,
    pub searxng_url: Option<String>,
    pub brave_api_key: Option<String>,
    pub mcp_search_url: Option<String>,
    pub mcp_search_token: Option<String>,
    pub mcp_search_tool: String,
    pub fetch_pages: bool,

    // Access control
    pub enable_public_ui: bool,
    pub ui_admin_user: String,
    pub ui_admin_password: Option<String>,
    pub public_host_suffixes: Vec<String>,
    pub internal_tokens: Vec<String>,

    // Billing
    pub billing_enabled: bool,
    pub payment_backend: String,
    pub l402_enabled: bool,
    pub l402_root_key: Option<String>,
    pub invoice_expiry_secs: u64,
    pub msat_per_credit: u64,
    pub cln_rest_url: Option<String>,
    pub cln_rune: Option<String>,
    pub cln_ca_cert: Option<String>,
    pub btcpay_url: Option<String>,
    pub btcpay_store_id: Option<String>,
    pub btcpay_api_key: Option<String>,
    pub btcpay_webhook_secret: Option<String>,
    pub lnbits_url: Option<String>,
    pub lnbits_invoice_key: Option<String>,

    // Fiat (phase 2)
    pub enable_stripe: bool,
    pub stripe_secret_key: Option<String>,
    pub stripe_webhook_secret: Option<String>,
    pub stripe_currency: String,
    pub stripe_payment_methods: Vec<String>,
    pub stripe_credits_per_minor: u64,
    pub enable_paypay: bool,
    pub paypay_base_url: String,
    pub paypay_api_key: Option<String>,
    pub paypay_api_secret: Option<String>,
    pub paypay_merchant_id: Option<String>,
    pub paypay_credits_per_jpy: u64,
}

impl Config {
    pub fn from_env() -> Self {
        let payment_backend = s("PAYMENT_BACKEND", "none");
        Config {
            listen: s("LISTEN_ADDR", "0.0.0.0:8080"),
            db_path: s("DB_PATH", "/data/product-research.db"),
            public_base_url: s("PUBLIC_BASE_URL", "http://product-research.home.arpa"),
            llm_base_url: s(
                "LLM_BASE_URL",
                "http://llama-swap-upstream.ai-bridge.svc.cluster.local:8080",
            )
            .trim_end_matches('/')
            .trim_end_matches("/v1")
            .to_string(),
            llm_api_key: opt("LLM_API_KEY"),
            default_model: s("DEFAULT_LLM_MODEL", ""),
            llm_timeout_secs: n("LLM_TIMEOUT_SECS", 300),
            max_concurrent_research: n("MAX_CONCURRENT_RESEARCH", 2usize).max(1),
            search_backends: list("SEARCH_BACKENDS", "searxng,brave,mcp"),
            searxng_url: opt("SEARXNG_URL"),
            brave_api_key: opt("BRAVE_API_KEY"),
            mcp_search_url: opt("MCP_SEARCH_URL"),
            mcp_search_token: opt("MCP_SEARCH_TOKEN"),
            mcp_search_tool: s("MCP_SEARCH_TOOL", "web_search"),
            fetch_pages: b("FETCH_PAGES", true),
            enable_public_ui: b("ENABLE_PUBLIC_UI", false),
            ui_admin_user: s("UI_ADMIN_USER", "admin"),
            ui_admin_password: opt("UI_ADMIN_PASSWORD"),
            public_host_suffixes: list("PUBLIC_HOST_SUFFIXES", ""),
            internal_tokens: env::var("MCP_INTERNAL_TOKENS")
                .unwrap_or_default()
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| t.len() >= 24 && t != "REPLACE_ME")
                .collect(),
            billing_enabled: b("BILLING_ENABLED", true),
            l402_enabled: b("L402_ENABLED", true) && payment_backend != "none",
            payment_backend,
            l402_root_key: opt("L402_ROOT_KEY"),
            invoice_expiry_secs: n("INVOICE_EXPIRY_SECS", 900),
            msat_per_credit: n("MSAT_PER_CREDIT", 1000u64).max(1),
            cln_rest_url: opt("CLN_REST_URL"),
            cln_rune: opt("CLN_RUNE"),
            cln_ca_cert: opt("CLN_CA_CERT"),
            btcpay_url: opt("BTCPAY_URL"),
            btcpay_store_id: opt("BTCPAY_STORE_ID"),
            btcpay_api_key: opt("BTCPAY_API_KEY"),
            btcpay_webhook_secret: opt("BTCPAY_WEBHOOK_SECRET"),
            lnbits_url: opt("LNBITS_URL"),
            lnbits_invoice_key: opt("LNBITS_INVOICE_KEY"),
            enable_stripe: b("ENABLE_STRIPE", false),
            stripe_secret_key: opt("STRIPE_SECRET_KEY"),
            stripe_webhook_secret: opt("STRIPE_WEBHOOK_SECRET"),
            stripe_currency: s("STRIPE_CURRENCY", "usd").to_ascii_lowercase(),
            stripe_payment_methods: list("STRIPE_PAYMENT_METHODS", "card"),
            stripe_credits_per_minor: n("STRIPE_CREDITS_PER_MINOR", 10u64),
            enable_paypay: b("ENABLE_PAYPAY", false),
            paypay_base_url: s("PAYPAY_BASE_URL", "https://stg-api.sandbox.paypay.ne.jp"),
            paypay_api_key: opt("PAYPAY_API_KEY"),
            paypay_api_secret: opt("PAYPAY_API_SECRET"),
            paypay_merchant_id: opt("PAYPAY_MERCHANT_ID"),
            paypay_credits_per_jpy: n("PAYPAY_CREDITS_PER_JPY", 2u64),
        }
    }

    /// Refuse to start in states that would silently expose something.
    pub fn validate(&self) -> Result<(), String> {
        if self.enable_public_ui
            && self
                .ui_admin_password
                .as_deref()
                .is_none_or(|p| p.len() < 16)
        {
            return Err("ENABLE_PUBLIC_UI=true requires UI_ADMIN_PASSWORD (>= 16 chars)".into());
        }
        if self.l402_enabled && self.l402_root_key.as_deref().is_none_or(|k| k.len() < 32) {
            return Err(
                "L402 needs L402_ROOT_KEY (>= 32 chars); set L402_ENABLED=false to disable".into(),
            );
        }
        match self.payment_backend.as_str() {
            "none" | "fake" | "cln" | "btcpay" | "lnbits" => Ok(()),
            o => Err(format!(
                "PAYMENT_BACKEND={o}: expected none|fake|cln|btcpay|lnbits"
            )),
        }
    }
}

/// Settings of the `gateway` subcommand (ai-bridge namespace).
#[derive(Clone, Debug)]
pub struct GatewayConfig {
    pub listen: String,
    pub upstream_url: String,
    pub upstream_api_key: Option<String>,
    pub proxy_api_key: Option<String>,
    pub sync_token: Option<String>,
    pub allowed_cidrs: Vec<String>,
    pub upstream_port: u16,
    pub namespace: String,
    pub endpointslice: String,
    pub probe_interval_secs: u64,
    pub probe_hostnames: Vec<String>,
    pub probe_subnet_scan: bool,
    pub public_host_suffixes: Vec<String>,
    /// Pay-as-you-go through the shared billing service (None = owner key only).
    pub meter: Option<crate::metering::MeterConfig>,
}

impl GatewayConfig {
    pub fn from_env() -> Self {
        GatewayConfig {
            listen: s("LISTEN_ADDR", "0.0.0.0:8080"),
            upstream_url: s(
                "LLM_UPSTREAM_URL",
                "http://llama-swap-upstream.ai-bridge.svc.cluster.local:8080",
            )
            .trim_end_matches('/')
            .to_string(),
            upstream_api_key: opt("LLM_UPSTREAM_API_KEY"),
            proxy_api_key: opt("LLM_PROXY_API_KEY").filter(|k| k.len() >= 24),
            sync_token: opt("UPSTREAM_SYNC_TOKEN").filter(|k| k.len() >= 24),
            allowed_cidrs: list("ALLOWED_UPSTREAM_CIDRS", "192.168.8.0/24"),
            upstream_port: n("LLM_UPSTREAM_PORT", 8080u16),
            namespace: s("POD_NAMESPACE", "ai-bridge"),
            endpointslice: s("ENDPOINTSLICE_NAME", "llama-swap-upstream-workstation"),
            probe_interval_secs: n("PROBE_INTERVAL_SECS", 20u64),
            probe_hostnames: list("PROBE_HOSTNAMES", ""),
            probe_subnet_scan: b("PROBE_SUBNET_SCAN", false),
            public_host_suffixes: list("PUBLIC_HOST_SUFFIXES", ""),
            meter: match (opt("BILLING_URL"), opt("BILLING_SERVICE_TOKEN")) {
                (Some(url), Some(token)) if token.len() >= 24 => {
                    let prices = crate::metering::Prices::parse(&s("LLM_PRICES", ""))
                        .unwrap_or_else(|e| panic!("{e}"));
                    Some(crate::metering::MeterConfig {
                        billing_url: url.trim_end_matches('/').to_string(),
                        service_token: token,
                        topup_url: s("BILLING_PUBLIC_URL", "the billing portal"),
                        prices,
                        max_output_tokens: n("LLM_MAX_OUTPUT_TOKENS", 4096u64).max(1),
                        request_fee_micros: n("LLM_REQUEST_FEE_MICROS", 0i64).max(0),
                        max_body_bytes: n("LLM_MAX_BODY_BYTES", 8usize << 20),
                        tls: opt("BILLING_CA_FILE").map(|ca_file| crate::metering::BillingTls {
                            ca_file,
                            cert_file: s("BILLING_CLIENT_CERT", "/billing-tls/tls.crt"),
                            key_file: s("BILLING_CLIENT_KEY", "/billing-tls/tls.key"),
                        }),
                        allow_plaintext: b("BILLING_ALLOW_PLAINTEXT", false),
                    })
                }
                _ => None,
            },
        }
    }
}
