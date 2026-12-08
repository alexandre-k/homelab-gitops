//! sec-sentinel — low-memory security sentinel for a k3s homelab.
//!
//!   sec-sentinel [serve]                          run the daemon
//!   sec-sentinel pulse [HOURS]                    security digest
//!   sec-sentinel inspect NAMESPACE [POD]          connections / processes of a pod
//!   sec-sentinel quarantine NS DEPLOY [--scale-zero] [--confirm CODE]
//!   sec-sentinel release NS DEPLOY
//!   sec-sentinel merge PR [--force]               approve + squash-merge a PR
//!   sec-sentinel emergency-stop [APP]             suspend Flux, freeze Renovate, isolate APP
//!   sec-sentinel resume                           lift the freeze, resume Flux
//!
//! CLI commands talk to the daemon at $SENTINEL_URL (default http://127.0.0.1:8080)
//! with $SENTINEL_API_TOKEN, e.g. `kubectl -n security exec deploy/sec-sentinel -- sec-sentinel pulse`.

mod alert;
mod app;
mod config;
mod control;
mod detect;
mod github;
mod k8s;
mod loki;
mod matrix;
mod mcp;

use std::sync::Arc;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let code = rt.block_on(async move {
        match args.first().map(String::as_str) {
            None | Some("serve") => serve().await,
            Some("pulse") => cli_get(&format!("/api/pulse?hours={}", args.get(1).map(String::as_str).unwrap_or("24"))).await,
            Some("inspect") if args.len() >= 2 => {
                let pod = args.get(2).map(String::as_str).unwrap_or("");
                cli_get(&format!("/api/inspect?namespace={}&pod={}", app::urlencode(&args[1]), app::urlencode(pod))).await
            }
            Some(cmd @ ("quarantine" | "release")) if args.len() >= 3 => {
                let flag = |f: &str| args.iter().position(|a| a == f);
                let body = serde_json::json!({
                    "namespace": args[1],
                    "deployment": args[2],
                    "scale_zero": flag("--scale-zero").is_some(),
                    "confirm": flag("--confirm").and_then(|i| args.get(i + 1)).cloned().unwrap_or_default(),
                });
                cli_post(&format!("/api/{cmd}"), &body).await
            }
            Some("merge") if args.len() >= 2 => {
                let pr: u64 = args[1].trim_start_matches('#').parse().unwrap_or(0);
                cli_post("/api/approve", &serde_json::json!({"pr_number": pr, "force": args.iter().any(|a| a == "--force")})).await
            }
            Some("emergency-stop") => cli_post("/api/emergency-stop", &serde_json::json!({"app_name": args.get(1).cloned().unwrap_or_default()})).await,
            Some("resume") => cli_post("/api/resume", &serde_json::json!({})).await,
            Some("-h" | "--help" | "help") => {
                println!("{}", include_str!("main.rs").lines().take_while(|l| l.starts_with("//!")).map(|l| l.trim_start_matches("//!").trim_start_matches(' ')).collect::<Vec<_>>().join("\n"));
                0
            }
            Some(other) => {
                eprintln!("unknown command {other:?}; try --help");
                2
            }
        }
    });
    std::process::exit(code);
}

async fn serve() -> i32 {
    let cfg = match config::Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("config: {e}");
            return 1;
        }
    };
    let listen = cfg.listen.clone();
    let poll = Duration::from_secs(cfg.poll_seconds.max(1));
    let app = Arc::new(app::App::new(cfg));
    if app.api_token.is_empty() {
        app::log(
            "warn",
            &serde_json::json!({"msg": "SENTINEL_API_TOKEN empty: MCP/API will reject every request"}),
        );
    }
    app.load_state().await;

    if app.matrix.is_some() {
        let m = app.clone();
        tokio::spawn(async move { m.matrix.clone().expect("matrix").run(&m).await });
    }
    if app.gh.is_some() {
        let w = app.clone();
        tokio::spawn(async move { w.watch_freeze().await });
    }

    let worker = app.clone();
    tokio::spawn(async move {
        worker.backfill().await;
        let mut tick = tokio::time::interval(poll);
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            worker.poll().await;
            n += 1;
            if n.is_multiple_of((300 / poll.as_secs().max(1)).max(1)) {
                worker.save_state().await;
            }
        }
    });

    let listener = match tokio::net::TcpListener::bind(&listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("bind {listen}: {e}");
            return 1;
        }
    };
    app::log(
        "info",
        &serde_json::json!({"msg": "sec-sentinel listening", "addr": listen}),
    );
    let shutdown_state = app.clone();
    let res = axum::serve(listener, mcp::router(app))
        .with_graceful_shutdown(async {
            // Kubernetes stops pods with SIGTERM; Ctrl-C for local runs.
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("SIGTERM handler");
            tokio::select! {
                _ = term.recv() => {},
                _ = tokio::signal::ctrl_c() => {},
            }
        })
        .await;
    shutdown_state.save_state().await;
    if let Err(e) = res {
        eprintln!("server: {e}");
        return 1;
    }
    0
}

fn cli_base() -> (String, String) {
    (
        std::env::var("SENTINEL_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
        std::env::var("SENTINEL_API_TOKEN").unwrap_or_default(),
    )
}

async fn cli_finish(r: Result<reqwest::Response, reqwest::Error>) -> i32 {
    match r {
        Ok(resp) => {
            let ok = resp.status().is_success();
            println!("{}", resp.text().await.unwrap_or_default());
            if ok { 0 } else { 1 }
        }
        Err(e) => {
            eprintln!("request failed: {e}");
            1
        }
    }
}

async fn cli_get(path: &str) -> i32 {
    let (base, token) = cli_base();
    cli_finish(
        reqwest::Client::new()
            .get(format!("{base}{path}"))
            .bearer_auth(token)
            .send()
            .await,
    )
    .await
}

async fn cli_post(path: &str, body: &serde_json::Value) -> i32 {
    let (base, token) = cli_base();
    cli_finish(
        reqwest::Client::new()
            .post(format!("{base}{path}"))
            .bearer_auth(token)
            .json(body)
            .send()
            .await,
    )
    .await
}
