//! Matrix command listener over /sync long-polling: no inbound port, no extra pod.
//! Listens in exactly one room (MATRIX_ROOM_ID) and obeys only MATRIX_ALLOWED_USERS.
//! The room must be unencrypted (the bot has no E2EE stack, by design: zero extra RAM).

use crate::app::{App, log};
use crate::detect::now_secs;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

static TXN: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct Matrix {
    http: reqwest::Client,
    hs: String,
    token: String,
    pub room: String,
    allowed: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Command {
    Merge { pr: u64, force: bool },
    Stop { app: Option<String> },
    Resume,
    Pulse,
    Help,
}

pub fn parse(body: &str) -> Option<Result<Command, String>> {
    let body = body.trim();
    if !body.starts_with('!') {
        return None;
    }
    let mut it = body.split_whitespace();
    let cmd = it.next()?.to_ascii_lowercase();
    let rest: Vec<&str> = it.collect();
    Some(match cmd.as_str() {
        "!merge" | "!approve" => {
            let force = rest.contains(&"--force");
            match rest
                .iter()
                .find(|a| !a.starts_with("--"))
                .map(|a| a.trim_start_matches('#').parse::<u64>())
            {
                Some(Ok(pr)) => Ok(Command::Merge { pr, force }),
                _ => Err("usage: !merge <pr_number> [--force]".into()),
            }
        }
        "!emergency-stop" | "!stop" | "!freeze" => Ok(Command::Stop {
            app: rest.first().map(|s| s.to_string()),
        }),
        "!resume" => Ok(Command::Resume),
        "!pulse" | "!status" => Ok(Command::Pulse),
        "!help" => Ok(Command::Help),
        _ => return None, // not ours: other bots may share the room
    })
}

const HELP: &str = "sec-sentinel commands:\n  !merge <pr> [--force]   approve + squash-merge (auto-merge if checks are still running)\n  !emergency-stop [app]   suspend Flux, freeze Renovate, isolate+scale-to-0 [app]\n  !resume                 lift the freeze, resume Flux\n  !pulse                  security digest (last hour)";

impl Matrix {
    pub fn from_env() -> Option<Self> {
        let get = |k: &str| {
            std::env::var(k)
                .ok()
                .filter(|v| !v.trim().is_empty() && !v.starts_with("REPLACE_ME"))
        };
        let (hs, token, room) = (
            get("MATRIX_HOMESERVER_URL")?,
            get("MATRIX_ACCESS_TOKEN")?,
            get("MATRIX_ROOM_ID")?,
        );
        let allowed: Vec<String> = get("MATRIX_ALLOWED_USERS")?
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if allowed.is_empty() {
            return None;
        }
        Some(Self {
            // > sync timeout (30 s)
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .build()
                .ok()?,
            hs: hs.trim_end_matches('/').to_string(),
            token,
            room,
            allowed,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/_matrix/client/v3{path}", self.hs)
    }

    pub async fn send(&self, text: &str) -> Result<(), String> {
        let txn = format!(
            "sec-sentinel-{}-{}",
            now_secs(),
            TXN.fetch_add(1, Ordering::Relaxed)
        );
        let room = crate::app::urlencode(&self.room);
        let html = format!(
            "<pre>{}</pre>",
            text.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        );
        let r = self
            .http
            .put(self.url(&format!("/rooms/{room}/send/m.room.message/{txn}")))
            .bearer_auth(&self.token)
            .json(&json!({"msgtype": "m.notice", "body": text, "format": "org.matrix.custom.html", "formatted_body": html}))
            .send()
            .await
            .map_err(|e| format!("matrix send: {e}"))?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(format!("matrix send: HTTP {}", r.status()))
        }
    }

    async fn get(&self, path: &str) -> Result<Value, String> {
        let r = self
            .http
            .get(self.url(path))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("matrix: {e}"))?;
        let code = r.status();
        let v = r.json::<Value>().await.unwrap_or(Value::Null);
        if code.is_success() {
            Ok(v)
        } else {
            Err(format!(
                "matrix {path}: HTTP {code} {}",
                v["error"].as_str().unwrap_or("")
            ))
        }
    }

    pub async fn run(&self, app: &App) {
        let me = loop {
            match self.get("/account/whoami").await {
                Ok(v) => break v["user_id"].as_str().unwrap_or("").to_string(),
                // A rejected token will not fix itself: stop instead of hammering the homeserver.
                Err(e) if e.contains("HTTP 401") || e.contains("HTTP 403") => {
                    log(
                        "error",
                        &json!({"msg": format!("matrix disabled (token rejected): {e}")}),
                    );
                    return;
                }
                Err(e) => {
                    log(
                        "warn",
                        &json!({"msg": format!("matrix unavailable, retrying in 30s: {e}")}),
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
            }
        };
        let room = crate::app::urlencode(&self.room);
        let _ = self
            .http
            .post(self.url(&format!("/join/{room}")))
            .bearer_auth(&self.token)
            .json(&json!({}))
            .send()
            .await;
        let filter = json!({
            "presence": {"types": []},
            "account_data": {"types": []},
            "room": {
                "rooms": [self.room],
                "timeline": {"limit": 20, "types": ["m.room.message", "m.room.encrypted"]},
                "state": {"types": []}, "ephemeral": {"types": []}, "account_data": {"types": []}
            }
        })
        .to_string();
        let filter = crate::app::urlencode(&filter);
        // Initial sync only establishes the cursor: commands sent while we were down are
        // NOT replayed (a stale !emergency-stop or !merge must not fire hours later).
        let mut since = loop {
            match self.get(&format!("/sync?filter={filter}&timeout=0")).await {
                Ok(v) => break v["next_batch"].as_str().unwrap_or("").to_string(),
                Err(e) => {
                    log("warn", &json!({"msg": format!("matrix initial sync: {e}")}));
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
            }
        };
        log(
            "info",
            &json!({"msg": "matrix listener ready", "room": self.room, "user": me}),
        );
        loop {
            let v = match self
                .get(&format!(
                    "/sync?filter={filter}&timeout=30000&since={}",
                    crate::app::urlencode(&since)
                ))
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    log("warn", &json!({"msg": format!("matrix sync: {e}")}));
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    continue;
                }
            };
            if let Some(nb) = v["next_batch"].as_str() {
                since = nb.to_string();
            }
            let events = v["rooms"]["join"][&self.room]["timeline"]["events"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for ev in events {
                let sender = ev["sender"].as_str().unwrap_or("");
                if sender == me || !self.allowed.iter().any(|a| a == sender) {
                    continue; // strictly ignore everyone else
                }
                if ev["type"] == "m.room.encrypted" {
                    let _ = self.send("⚠️ This room is end-to-end encrypted; sec-sentinel cannot read commands here. Use an unencrypted room.").await;
                    continue;
                }
                let Some(cmd) = parse(ev["content"]["body"].as_str().unwrap_or("")) else {
                    continue;
                };
                let reply = match cmd {
                    Err(usage) => usage,
                    Ok(Command::Help) => HELP.to_string(),
                    Ok(Command::Pulse) => app.pulse(1).await,
                    Ok(Command::Merge { pr, force }) => match app.approve_pr(pr, force).await {
                        Ok(t) => t,
                        Err(e) => format!("❌ {e}"),
                    },
                    // emergency_stop / resume post their own summary to the room
                    Ok(Command::Stop { app: a }) => {
                        app.emergency_stop(a.as_deref(), &format!("Matrix {sender}"))
                            .await;
                        continue;
                    }
                    Ok(Command::Resume) => {
                        app.resume(&format!("Matrix {sender}")).await;
                        continue;
                    }
                };
                log(
                    "matrix-command",
                    &json!({"sender": sender, "body": ev["content"]["body"]}),
                );
                if let Err(e) = self.send(&reply).await {
                    log("warn", &json!({"msg": e}));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(
            parse("!merge 42"),
            Some(Ok(Command::Merge {
                pr: 42,
                force: false
            }))
        );
        assert_eq!(
            parse("!approve #7 --force"),
            Some(Ok(Command::Merge { pr: 7, force: true }))
        );
        assert!(matches!(parse("!merge abc"), Some(Err(_))));
        assert_eq!(
            parse("!emergency-stop"),
            Some(Ok(Command::Stop { app: None }))
        );
        assert_eq!(
            parse("!stop qa-demo/demo"),
            Some(Ok(Command::Stop {
                app: Some("qa-demo/demo".into())
            }))
        );
        assert_eq!(parse("!freeze"), Some(Ok(Command::Stop { app: None })));
        assert_eq!(parse(" !resume "), Some(Ok(Command::Resume)));
        assert_eq!(parse("hello !merge 1"), None);
        assert_eq!(parse("!unknown"), None);
    }
}
