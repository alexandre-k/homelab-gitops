//! product-research: MCP product-research engine + billable API (serve), and the
//! llama-swap LAN bridge (gateway). One small static binary for both workloads.

mod api;
mod app;
mod billing;
mod config;
mod db;
mod gateway;
mod llm;
mod mcp;
mod metering;
mod research;
mod search;
mod ui;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::get;
use std::sync::{Arc, Mutex};

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "serve".into());
    // Current-thread runtime + a tiny blocking pool (SQLite) keeps RSS low.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(4)
        .thread_stack_size(512 * 1024)
        .build()
        .expect("tokio runtime");
    let res = match cmd.as_str() {
        "serve" => rt.block_on(serve()),
        "gateway" => rt.block_on(run_gateway()),
        "version" | "--version" => {
            println!("product-research {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(format!(
            "usage: product-research [serve|gateway|version] (got {cmd})"
        )),
    };
    if let Err(e) = res {
        eprintln!("fatal: {e}");
        std::process::exit(1);
    }
}

async fn shutdown() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("SIGTERM handler");
    tokio::select! {
        _ = term.recv() => {},
        _ = tokio::signal::ctrl_c() => {},
    }
}

async fn serve() -> Result<(), String> {
    let cfg = config::Config::from_env();
    cfg.validate()?;
    let db = db::Db::open(&cfg.db_path).map_err(|e| e.to_string())?;
    let billing = Arc::new(billing::Billing::new(&cfg, db.clone())?);
    let engine = Arc::new(research::Engine {
        llm: llm::Llm::new(
            &cfg.llm_base_url,
            cfg.llm_api_key.clone(),
            &cfg.default_model,
            cfg.llm_timeout_secs,
        ),
        search: search::Search::new(&cfg),
        slots: Arc::new(tokio::sync::Semaphore::new(cfg.max_concurrent_research)),
    });
    let app = Arc::new(app::App {
        cfg: cfg.clone(),
        db,
        billing: billing.clone(),
        engine,
        metrics: Default::default(),
        jobs: Mutex::new(Default::default()),
        key_bucket: Mutex::new((0, 0)),
    });
    if billing.ln.is_some() || billing.stripe.is_some() || billing.paypay.is_some() {
        tokio::spawn(billing.clone().poll_loop());
    }
    let ops = Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route(
            "/readyz",
            get(
                |axum::extract::State(app): axum::extract::State<Arc<app::App>>| async move {
                    match app.db.trial_balance().await {
                        Ok(0) => (axum::http::StatusCode::OK, "ready"),
                        Ok(_) => (
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                            "ledger out of balance",
                        ),
                        Err(_) => (
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            "database unavailable",
                        ),
                    }
                },
            ),
        )
        .route(
            "/metrics",
            get(
                |axum::extract::State(app): axum::extract::State<Arc<app::App>>| async move {
                    app.metrics_text()
                },
            ),
        );
    let router = Router::new()
        .merge(ops)
        .merge(api::router())
        .merge(mcp::router())
        .merge(ui::router(app.clone()))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .with_state(app);
    eprintln!(
        "product-research {} on {} (llm={}, payment={}, l402={}, search=[{}], public_ui={})",
        env!("CARGO_PKG_VERSION"),
        cfg.listen,
        cfg.llm_base_url,
        cfg.payment_backend,
        billing.l402_available(),
        cfg.search_backends.join(","),
        cfg.enable_public_ui
    );
    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .map_err(|e| format!("bind {}: {e}", cfg.listen))?;
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await
        .map_err(|e| e.to_string())
}

async fn run_gateway() -> Result<(), String> {
    let cfg = config::GatewayConfig::from_env();
    let listen = cfg.listen.clone();
    eprintln!(
        "llm-gateway {} on {listen} (upstream={}, metered={}, owner-key={}, sync={}, cidrs=[{}], probe={}s scan={})",
        env!("CARGO_PKG_VERSION"),
        cfg.upstream_url,
        cfg.meter
            .as_ref()
            .map(|m| m.billing_url.as_str())
            .unwrap_or("OFF"),
        if cfg.proxy_api_key.is_some() {
            "on"
        } else {
            "OFF (no LLM_PROXY_API_KEY)"
        },
        if cfg.sync_token.is_some() {
            "on"
        } else {
            "OFF (no UPSTREAM_SYNC_TOKEN)"
        },
        cfg.allowed_cidrs.join(","),
        cfg.probe_interval_secs,
        cfg.probe_subnet_scan
    );
    let gw = Arc::new(gateway::Gw::new(cfg));
    tokio::spawn(gw.clone().probe_loop());
    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .map_err(|e| format!("bind {listen}: {e}"))?;
    axum::serve(listener, gateway::router(gw))
        .with_graceful_shutdown(shutdown())
        .await
        .map_err(|e| e.to_string())
}
