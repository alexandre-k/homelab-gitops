//! billing: one prepaid wallet for every homelab service.
//!
//!   billing serve                         portal (:8080) + service API (:8081)
//!   billing migrate                       apply the schema and exit
//!   billing new-account                   print a fresh account number
//!   billing grant <account number> <usd>  add (or, negative, remove) credit by hand
//!   billing balance <account number>
//!
//! Run the admin commands with `kubectl -n billing exec deploy/billing -- billing …`.

mod app;
mod apps;
mod config;
mod db;
mod ids;
mod pay;
mod ratelimit;
mod tls;

use pay::PayStatus;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    if let Err(e) = rt.block_on(run(args)) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// "12.50" → 12_500_000 micro-USD (at most 6 decimals).
fn parse_usd(s: &str) -> Result<i64, String> {
    let (neg, s) = s.strip_prefix('-').map(|r| (true, r)).unwrap_or((false, s));
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    if frac.len() > 6 || whole.is_empty() && frac.is_empty() {
        return Err(format!("bad amount {s}"));
    }
    let w: i64 = if whole.is_empty() {
        0
    } else {
        whole.parse().map_err(|_| format!("bad amount {s}"))?
    };
    let f: i64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<6}")
            .parse()
            .map_err(|_| format!("bad amount {s}"))?
    };
    let v = w
        .checked_mul(db::MICROS_PER_USD)
        .and_then(|x| x.checked_add(f))
        .ok_or("amount too large")?;
    Ok(if neg { -v } else { v })
}

fn usd(micros: i64) -> String {
    format!("${:.2}", micros as f64 / db::MICROS_PER_USD as f64)
}

async fn run(args: Vec<String>) -> Result<(), String> {
    let cmd = args.first().map(String::as_str).unwrap_or("serve");
    if cmd == "version" {
        println!("billing {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let cfg = config::Config::from_env()?;
    let db = db::Db::connect(
        &cfg.database_url,
        cfg.db_pool_size,
        cfg.account_pepper.clone(),
    )
    .await
    .map_err(|e| format!("{e:?}"))?;
    db.migrate().await.map_err(|e| format!("migrate: {e:?}"))?;
    let lookup = |n: Option<&String>| -> Result<String, String> {
        n.and_then(|n| ids::normalize_account_number(n))
            .ok_or("give a 16-digit account number".into())
    };
    match cmd {
        "migrate" => Ok(()),
        "new-account" => {
            let (_, n) = db.create_account().await.map_err(|e| format!("{e:?}"))?;
            println!("{}", ids::format_account_number(&n));
            Ok(())
        }
        "grant" => {
            let digits = lookup(args.get(1))?;
            let amount = parse_usd(args.get(2).ok_or("give an amount in USD")?)?;
            let id = db
                .account_by_number(&digits)
                .await
                .map_err(|e| format!("{e:?}"))?;
            let b = db.grant(&id, amount).await.map_err(|e| format!("{e:?}"))?;
            println!("new balance {}", usd(b));
            Ok(())
        }
        "balance" => {
            let id = db
                .account_by_number(&lookup(args.get(1))?)
                .await
                .map_err(|e| format!("{e:?}"))?;
            println!(
                "{}",
                usd(db.balance(&id).await.map_err(|e| format!("{e:?}"))?)
            );
            Ok(())
        }
        "serve" => serve(cfg, db).await,
        other => Err(format!(
            "usage: billing [serve|migrate|new-account|grant <number> <usd>|balance <number>|version] (got {other})"
        )),
    }
}

async fn serve(cfg: config::Config, db: db::Db) -> Result<(), String> {
    let provider = pay::Provider::from_config(&cfg)?;
    eprintln!(
        "billing {} public={} internal={} payments={} services=[{}]",
        env!("CARGO_PKG_VERSION"),
        cfg.listen,
        cfg.internal_listen,
        provider.as_ref().map(|p| p.name()).unwrap_or("none"),
        cfg.service_tokens
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(",")
    );
    let tls_cfg = cfg
        .internal_tls
        .as_ref()
        .map(tls::server_config)
        .transpose()?;
    eprintln!(
        "internal API: {}",
        match &cfg.internal_tls {
            Some(t) if t.client_ca.is_some() => "TLS + client certificates (mTLS)",
            Some(_) => "TLS",
            None => "PLAIN HTTP (set INTERNAL_TLS_CERT outside development)",
        }
    );
    let app_ids: Vec<String> = cfg.apps.public_list().into_iter().map(|a| a.id).collect();
    match db.backfill_app_keys(&app_ids).await {
        Ok(0) => {}
        Ok(n) => eprintln!("marked {n} older Connect keys with their app"),
        Err(e) => eprintln!("backfill app keys: {e:?}"),
    }
    let (listen, internal_listen) = (cfg.listen.clone(), cfg.internal_listen.clone());
    let app = Arc::new(app::App::new(cfg, db, provider));
    tokio::spawn(jobs(app.clone()));
    let public = tokio::net::TcpListener::bind(&listen)
        .await
        .map_err(|e| e.to_string())?;
    let internal = tokio::net::TcpListener::bind(&internal_listen)
        .await
        .map_err(|e| e.to_string())?;
    let p = axum::serve(
        public,
        app::public_router(app.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown());
    let router = app::internal_router(app);
    let i = async move {
        match tls_cfg {
            Some(c) => tls::serve(internal, c, router, shutdown()).await,
            None => axum::serve(internal, router)
                .with_graceful_shutdown(shutdown())
                .await
                .map_err(|e| e.to_string()),
        }
    };
    let (a, b) = tokio::join!(p, i);
    a.map_err(|e| e.to_string()).and(b)
}

async fn shutdown() {
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal");
    tokio::select! {
        _ = term.recv() => {},
        _ = tokio::signal::ctrl_c() => {},
    }
}

/// Background work: poll pending payments (webhooks can be missed), release holds a
/// service never captured, and run the retention jobs once a day.
async fn jobs(app: Arc<app::App>) {
    let mut tick: u64 = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        tick += 1;
        // Recently expired invoices are re-checked every 5 minutes for late payments.
        if let Ok(pending) = app.db.pending_payments(tick.is_multiple_of(10)).await {
            for p in pending {
                match app::refresh_payment(&app, &p.provider, &p.external_id).await {
                    Err(e) if p.expired => {
                        let _ = app.db.expire_payment(&p.provider, &p.external_id).await;
                        eprintln!("poll {}: {e}", p.id);
                    }
                    Err(e) => eprintln!("poll {}: {e}", p.id),
                    // Nothing received an hour after expiry: mark it expired. The late
                    // sweep above still credits it if the money shows up afterwards.
                    // `Processing` (paid, confirming) is never given up on here.
                    Ok(PayStatus::Pending) if p.expired => {
                        let _ = app.db.expire_payment(&p.provider, &p.external_id).await;
                    }
                    Ok(_) => {}
                }
            }
        }
        if tick.is_multiple_of(2) {
            match app.db.release_expired_holds().await {
                Ok(0) => {}
                Ok(n) => eprintln!("released {n} expired holds"),
                Err(e) => eprintln!("holds: {e:?}"),
            }
        }
        if tick % 2880 == 1 {
            let c = &app.cfg;
            match app
                .db
                .retention(
                    c.payment_retention_days,
                    c.ledger_detail_days,
                    c.inactive_purge_days,
                )
                .await
            {
                Ok(r) => eprintln!("{r}"),
                Err(e) => eprintln!("retention: {e:?}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usd_parsing() {
        assert_eq!(parse_usd("5"), Ok(5_000_000));
        assert_eq!(parse_usd("12.5"), Ok(12_500_000));
        assert_eq!(parse_usd("0.000001"), Ok(1));
        assert_eq!(parse_usd("-1.25"), Ok(-1_250_000));
        assert!(parse_usd("1.0000001").is_err());
        assert!(parse_usd("abc").is_err());
        assert_eq!(usd(1_234_567), "$1.23");
    }
}
