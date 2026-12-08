//! Turns raw log lines (Tetragon JSON, Vaultwarden, Traefik access logs) into
//! security events, keeps a bounded 24 h history and decides what is alert-worthy.

use crate::config::{Config, severity_rank};
use regex_lite::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;

const MAX_EVENTS: usize = 10_000;
const RETENTION_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Exec,
    Connect,
    Close,
    FileAccess,
    LoginFailed,
    LoginOk,
    AdminFailed,
    AdminAccess,
    Http,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SecEvent {
    pub ts: u64,
    pub kind: Option<Kind>,
    pub severity: &'static str,
    pub namespace: String,
    pub pod: String,
    pub container: String,
    pub binary: String,
    pub parent: String,
    pub detail: String,
    pub ip: String,
    pub country: String,
    pub dest: String,
    pub port: u16,
    pub status: u16,
    pub host: String,
    pub internal: bool,
    /// Matched a detection rule (shown in pulse, eligible for alerting).
    pub flagged: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Alert {
    pub rule: &'static str,
    pub severity: &'static str,
    pub key: String,
    pub text: String,
    pub namespace: String,
    pub pod: String,
    pub ip: String,
}

pub struct Detector {
    pub events: VecDeque<SecEvent>,
    pub seen_ips: HashSet<String>,
    pub seen_countries: HashSet<String>,
    ip_country: HashMap<String, (String, u64)>,
    pub open_conns: HashMap<(String, String), i64>,
    cooldown: HashMap<String, u64>,
    suspicious: Regex,
    ip_re: Regex,
}

impl Detector {
    pub fn new(cfg: &Config) -> Self {
        Self {
            events: VecDeque::new(),
            seen_ips: HashSet::new(),
            seen_countries: HashSet::new(),
            ip_country: HashMap::new(),
            open_conns: HashMap::new(),
            cooldown: HashMap::new(),
            suspicious: Regex::new(&cfg.suspicious_binaries).expect("suspicious_binaries regex"),
            ip_re: Regex::new(r"IP: ([0-9A-Fa-f:.]+[0-9A-Fa-f])").unwrap(),
        }
    }

    /// Record an event; returns an alert when a rule fires (and `alerting` is on).
    pub fn ingest(&mut self, cfg: &Config, mut ev: SecEvent, alerting: bool) -> Option<Alert> {
        let alert = self.evaluate(cfg, &mut ev);
        self.push(ev);
        let alert = alert?;
        if !alerting {
            return None;
        }
        let now = now_secs();
        if let Some(last) = self.cooldown.get(&alert.key)
            && now.saturating_sub(*last) < cfg.cooldown_seconds
        {
            return None;
        }
        self.cooldown.insert(alert.key.clone(), now);
        self.cooldown
            .retain(|_, t| now.saturating_sub(*t) < cfg.cooldown_seconds * 2);
        Some(alert)
    }

    fn push(&mut self, ev: SecEvent) {
        let cutoff = now_secs().saturating_sub(RETENTION_SECS);
        while self.events.front().is_some_and(|e| e.ts < cutoff) || self.events.len() >= MAX_EVENTS
        {
            self.events.pop_front();
        }
        self.events.push_back(ev);
    }

    fn count_recent(&self, window: u64, pred: impl Fn(&SecEvent) -> bool) -> usize {
        let cutoff = now_secs().saturating_sub(window);
        self.events
            .iter()
            .rev()
            .take_while(|e| e.ts >= cutoff)
            .filter(|e| pred(e))
            .count()
    }

    fn evaluate(&mut self, cfg: &Config, ev: &mut SecEvent) -> Option<Alert> {
        let where_ = format!("{}/{}", ev.namespace, ev.pod);
        match ev.kind? {
            Kind::Exec => {
                if !self.suspicious.is_match(&ev.binary) || exec_allowed(cfg, ev) {
                    return None;
                }
                ev.flagged = true;
                ev.severity = "critical";
                Some(Alert {
                    rule: "unexpected-exec",
                    severity: "critical",
                    key: format!("exec:{where_}:{}", ev.binary),
                    text: format!(
                        "🚨 CRITICAL — unexpected process in {where_} (container {}): `{}`, started by `{}`. \
                         A shell or network tool inside an app container usually means remote code execution. \
                         Triage: inspect_connections(\"{}\", \"{}\"). Contain: quarantine_app.",
                        ev.container,
                        truncate(&format!("{} {}", ev.binary, ev.detail), 200),
                        ev.parent,
                        ev.namespace,
                        ev.pod
                    ),
                    namespace: ev.namespace.clone(),
                    pod: ev.pod.clone(),
                    ip: String::new(),
                })
            }
            Kind::Close => {
                let k = (where_.clone(), format!("{}:{}", ev.dest, ev.port));
                if let Some(n) = self.open_conns.get_mut(&k) {
                    *n -= 1;
                    if *n <= 0 {
                        self.open_conns.remove(&k);
                    }
                }
                None
            }
            Kind::Connect => {
                *self
                    .open_conns
                    .entry((where_.clone(), format!("{}:{}", ev.dest, ev.port)))
                    .or_insert(0) += 1;
                let ip: IpAddr = ev.dest.parse().ok()?;
                ev.internal = cfg.is_internal(&ip);
                if ip.is_loopback() || cfg.is_allowed_dest(&ev.namespace, &ip, ev.port) {
                    return None;
                }
                // DNS to the cluster resolver is expected everywhere.
                if ev.port == 53 && ev.internal {
                    return None;
                }
                ev.flagged = true;
                ev.severity = if ev.internal { "high" } else { "critical" };
                let what = if ev.internal {
                    "an internal cluster/LAN address (lateral movement?)"
                } else {
                    "a non-allowlisted external address (reverse shell / C2?)"
                };
                Some(Alert {
                    rule: "unexpected-connection",
                    severity: ev.severity,
                    key: format!("conn:{where_}:{}:{}", ev.dest, ev.port),
                    text: format!(
                        "🚨 {} — {where_} (`{}`) opened a connection to {}:{}, {what}. \
                         NetworkPolicy should block it; the attempt itself is the signal. \
                         Triage: inspect_connections(\"{}\", \"{}\").",
                        ev.severity.to_uppercase(),
                        ev.binary,
                        ev.dest,
                        ev.port,
                        ev.namespace,
                        ev.pod
                    ),
                    namespace: ev.namespace.clone(),
                    pod: ev.pod.clone(),
                    ip: ev.dest.clone(),
                })
            }
            Kind::FileAccess => {
                ev.flagged = true;
                ev.severity = "critical";
                Some(Alert {
                    rule: "sensitive-file",
                    severity: "critical",
                    key: format!("file:{where_}:{}:{}", ev.binary, ev.detail),
                    text: format!(
                        "🚨 CRITICAL — `{}` in {where_} touched `{}`. Only the app binary should ever read it \
                         (vault DB / RSA keys / service-account token). Contain: quarantine_app.",
                        ev.binary, ev.detail
                    ),
                    namespace: ev.namespace.clone(),
                    pod: ev.pod.clone(),
                    ip: String::new(),
                })
            }
            Kind::LoginFailed | Kind::AdminFailed => {
                ev.country = self.country_of(&ev.ip);
                let window = cfg.brute_force.window_seconds;
                let ip = ev.ip.clone();
                let n = 1 + self.count_recent(window, |e| {
                    matches!(e.kind, Some(Kind::LoginFailed | Kind::AdminFailed)) && e.ip == ip
                });
                let total = 1 + self.count_recent(window, |e| {
                    matches!(e.kind, Some(Kind::LoginFailed | Kind::AdminFailed))
                });
                if ev.kind == Some(Kind::AdminFailed) {
                    ev.flagged = true;
                    ev.severity = "critical";
                    return Some(Alert {
                        rule: "admin-login-failed",
                        severity: "critical",
                        key: format!("adminfail:{}", ev.ip),
                        text: format!(
                            "🚨 CRITICAL — failed Vaultwarden /admin login from {} ({}). Nobody should be using the admin panel; \
                             consider `just rotate-secret vaultwarden-admin`.",
                            ev.ip,
                            or_unknown(&ev.country)
                        ),
                        namespace: ev.namespace.clone(),
                        pod: ev.pod.clone(),
                        ip: ev.ip.clone(),
                    });
                }
                let stuffing = total >= cfg.brute_force.threshold * 3;
                if n >= cfg.brute_force.threshold || stuffing {
                    ev.flagged = true;
                    ev.severity = "high";
                    let (key, text) = if n >= cfg.brute_force.threshold {
                        (
                            format!("brute:{}", ev.ip),
                            format!(
                                "⚠️ HIGH — {n} failed Vaultwarden logins from {} ({}) in {} min (brute force).",
                                ev.ip,
                                or_unknown(&ev.country),
                                window / 60
                            ),
                        )
                    } else {
                        (
                            "stuffing".to_string(),
                            format!(
                                "⚠️ HIGH — {total} failed Vaultwarden logins from many IPs in {} min (credential stuffing).",
                                window / 60
                            ),
                        )
                    };
                    return Some(Alert {
                        rule: "login-burst",
                        severity: "high",
                        key,
                        text,
                        namespace: ev.namespace.clone(),
                        pod: ev.pod.clone(),
                        ip: ev.ip.clone(),
                    });
                }
                None
            }
            Kind::LoginOk => {
                ev.country = self.country_of(&ev.ip);
                let new_ip = !ev.ip.is_empty() && self.seen_ips.insert(ev.ip.clone());
                let new_country =
                    !ev.country.is_empty() && self.seen_countries.insert(ev.country.clone());
                let unexpected = !ev.country.is_empty()
                    && !cfg.expected_countries.is_empty()
                    && !cfg
                        .expected_countries
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&ev.country));
                if !(new_ip || new_country || unexpected) {
                    return None;
                }
                ev.flagged = true;
                ev.severity = if unexpected || new_country {
                    "high"
                } else {
                    "warning"
                };
                Some(Alert {
                    rule: "login-new-origin",
                    severity: ev.severity,
                    key: format!("loginok:{}", ev.ip),
                    text: format!(
                        "{} — successful Vaultwarden login{} from {}{} ({}). If this wasn't you, change the master password and deauthorize sessions now.",
                        if ev.severity == "high" {
                            "⚠️ HIGH"
                        } else {
                            "ℹ️ NOTICE"
                        },
                        if ev.detail.is_empty() {
                            String::new()
                        } else {
                            format!(" for {}", ev.detail)
                        },
                        ev.ip,
                        if new_ip { " (new IP)" } else { "" },
                        if unexpected {
                            format!("unexpected country {}", ev.country)
                        } else {
                            or_unknown(&ev.country).to_string()
                        }
                    ),
                    namespace: ev.namespace.clone(),
                    pod: ev.pod.clone(),
                    ip: ev.ip.clone(),
                })
            }
            Kind::AdminAccess => {
                ev.flagged = true;
                ev.severity = "critical";
                Some(Alert {
                    rule: "admin-access",
                    severity: "critical",
                    key: format!("admin:{}", ev.ip),
                    text: format!(
                        "🚨 CRITICAL — request to Vaultwarden {} `{}` from {} ({}), HTTP {}. The admin panel should never be hit from the internet.",
                        ev.host,
                        ev.detail,
                        ev.ip,
                        or_unknown(&ev.country),
                        ev.status
                    ),
                    namespace: ev.namespace.clone(),
                    pod: ev.pod.clone(),
                    ip: ev.ip.clone(),
                })
            }
            Kind::Http => {
                if !ev.ip.is_empty() && !ev.country.is_empty() {
                    self.ip_country
                        .insert(ev.ip.clone(), (ev.country.clone(), ev.ts));
                    if self.ip_country.len() > 5000 {
                        let cutoff = now_secs().saturating_sub(3600);
                        self.ip_country.retain(|_, (_, t)| *t >= cutoff);
                    }
                }
                let probe = cfg
                    .scan
                    .probe_paths
                    .iter()
                    .any(|p| ev.detail.starts_with(p.as_str()));
                let (host, ip) = (ev.host.clone(), ev.ip.clone());
                if (400..500).contains(&ev.status) || probe {
                    let n = 1 + self.count_recent(cfg.scan.window_seconds, |e| {
                        e.kind == Some(Kind::Http)
                            && e.host == host
                            && e.ip == ip
                            && ((400..500).contains(&e.status) || e.flagged)
                    });
                    if probe || n >= cfg.scan.threshold_4xx {
                        ev.flagged = true;
                        ev.severity = "warning";
                        return Some(Alert {
                            rule: "path-scan",
                            severity: "warning",
                            key: format!("scan:{host}:{ip}"),
                            text: format!(
                                "⚠️ WARNING — {ip} ({}) is probing {host}: {n} 4xx in {} min, latest `{}` → {}.",
                                or_unknown(&ev.country),
                                cfg.scan.window_seconds / 60,
                                truncate(&ev.detail, 80),
                                ev.status
                            ),
                            namespace: ev.namespace.clone(),
                            pod: ev.pod.clone(),
                            ip,
                        });
                    }
                }
                if ev.status >= 500 {
                    let n = 1 + self.count_recent(cfg.spike_5xx.window_seconds, |e| {
                        e.kind == Some(Kind::Http) && e.host == host && e.status >= 500
                    });
                    if n >= cfg.spike_5xx.threshold {
                        ev.flagged = true;
                        ev.severity = "warning";
                        return Some(Alert {
                            rule: "5xx-spike",
                            severity: "warning",
                            key: format!("5xx:{host}"),
                            text: format!(
                                "⚠️ WARNING — {n} HTTP 5xx from {host} in {} min (crash loop, exploit attempts or overload).",
                                cfg.spike_5xx.window_seconds / 60
                            ),
                            namespace: ev.namespace.clone(),
                            pod: ev.pod.clone(),
                            ip: String::new(),
                        });
                    }
                }
                None
            }
        }
    }

    fn country_of(&self, ip: &str) -> String {
        self.ip_country
            .get(ip)
            .map(|(c, _)| c.clone())
            .unwrap_or_default()
    }

    pub fn vaultwarden_ip(&self, line: &str) -> String {
        self.ip_re
            .captures(line)
            .map(|c| c[1].to_string())
            .unwrap_or_default()
    }

    /// Parse one Tetragon JSON export line (only events from watched pods are kept).
    pub fn parse_tetragon(&self, cfg: &Config, line: &str, ts: u64) -> Option<SecEvent> {
        let v: Value = serde_json::from_str(line).ok()?;
        let (body, kind) = if let Some(b) = v.get("process_exec") {
            (b, Kind::Exec)
        } else {
            let b = v.get("process_kprobe")?;
            (b, Kind::Connect) // refined below
        };
        let proc_ = body.get("process")?;
        let pod = proc_.get("pod")?;
        let namespace = s(pod, &["namespace"]);
        let sandboxed = pod
            .get("pod_labels")
            .and_then(|l| l.get(&cfg.sandbox_label))
            .and_then(Value::as_str)
            == Some("true")
            || namespace.starts_with("qa-");
        if !(sandboxed || cfg.protected_namespaces.iter().any(|n| n == &namespace)) {
            return None;
        }
        let mut ev = SecEvent {
            ts,
            kind: Some(kind),
            severity: "info",
            namespace,
            pod: s(pod, &["name"]),
            container: s(pod, &["container", "name"]),
            binary: s(proc_, &["binary"]),
            parent: body
                .get("parent")
                .map(|p| s(p, &["binary"]))
                .unwrap_or_default(),
            detail: s(proc_, &["arguments"]),
            ..Default::default()
        };
        if kind == Kind::Exec {
            return Some(ev);
        }
        let func = s(body, &["function_name"]);
        let args = body
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        match func.as_str() {
            "security_socket_connect" | "tcp_connect" | "tcp_close" => {
                ev.kind = Some(if func == "tcp_close" {
                    Kind::Close
                } else {
                    Kind::Connect
                });
                for a in &args {
                    if let Some(sa) = a.get("sockaddr_arg") {
                        ev.dest = s(sa, &["addr"]);
                        ev.port = sa.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
                    } else if let Some(sk) = a.get("sock_arg") {
                        ev.dest = s(sk, &["daddr"]);
                        ev.port = sk.get("dport").and_then(Value::as_u64).unwrap_or(0) as u16;
                    }
                }
                if ev.dest.is_empty() {
                    return None;
                }
            }
            "security_file_permission" | "security_file_open" | "security_mmap_file" => {
                ev.kind = Some(Kind::FileAccess);
                ev.detail = args
                    .iter()
                    .find_map(|a| a.get("file_arg").map(|f| s(f, &["path"])))
                    .unwrap_or_default();
            }
            _ => return None,
        }
        Some(ev)
    }

    /// Vaultwarden application log line.
    pub fn parse_vaultwarden(&self, line: &str, pod: &str, ts: u64) -> Option<SecEvent> {
        let kind = if line.contains("Invalid admin token") {
            Kind::AdminFailed
        } else if line.contains("Username or password is incorrect")
            || line.contains("Invalid TOTP code")
        {
            Kind::LoginFailed
        } else if line.contains("logged in successfully") {
            Kind::LoginOk
        } else {
            return None;
        };
        let user = if kind == Kind::LoginOk {
            line.split("User ")
                .nth(1)
                .and_then(|r| r.split(" logged in").next())
                .unwrap_or("")
                .to_string()
        } else {
            String::new()
        };
        Some(SecEvent {
            ts,
            kind: Some(kind),
            severity: "info",
            namespace: "vaultwarden".into(),
            pod: pod.into(),
            ip: self.vaultwarden_ip(line),
            detail: user,
            ..Default::default()
        })
    }

    /// Traefik JSON access log (edge routes). CF-Connecting-IP / CF-IPCountry are kept by the Traefik config.
    pub fn parse_traefik(&self, cfg: &Config, line: &str, ts: u64) -> Option<SecEvent> {
        let v: Value = serde_json::from_str(line).ok()?;
        let obj = v.as_object()?;
        let header = |name: &str| {
            obj.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(&format!("request_{name}")))
                .and_then(|(_, v)| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let host = obj
            .get("RequestHost")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let path = obj
            .get("RequestPath")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut ip = header("CF-Connecting-IP");
        if ip.is_empty() {
            ip = obj
                .get("ClientHost")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        let is_vault = cfg.vault_hosts.iter().any(|h| h == &host);
        let kind = if is_vault
            && (path == "/admin" || path.starts_with("/admin/") || path.starts_with("/admin?"))
        {
            Kind::AdminAccess
        } else {
            Kind::Http
        };
        Some(SecEvent {
            ts,
            kind: Some(kind),
            severity: "info",
            namespace: obj
                .get("ServiceName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split('-')
                .next()
                .unwrap_or("")
                .to_string(),
            host,
            detail: path,
            ip,
            country: header("CF-IPCountry"),
            status: obj
                .get("DownstreamStatus")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u16,
            ..Default::default()
        })
    }
}

fn exec_allowed(cfg: &Config, ev: &SecEvent) -> bool {
    // The container entrypoint itself (parent is the runtime shim) is not an intrusion.
    let p = ev.parent.rsplit('/').next().unwrap_or("");
    if p.starts_with("containerd-shim") || p == "runc" || p == "crun" || ev.parent.is_empty() {
        return true;
    }
    cfg.exec_allow.iter().any(|a| {
        (a.namespace == ev.namespace || a.namespace == "*")
            && a.binary == ev.binary
            && a.parent.as_ref().is_none_or(|p| p == &ev.parent)
    })
}

fn s(v: &Value, path: &[&str]) -> String {
    let mut cur = v;
    for p in path {
        match cur.get(p) {
            Some(n) => cur = n,
            None => return String::new(),
        }
    }
    cur.as_str().unwrap_or("").to_string()
}

fn or_unknown(s: &str) -> &str {
    if s.is_empty() { "country unknown" } else { s }
}

pub fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn passes(min: &str, sev: &str) -> bool {
    severity_rank(sev) >= severity_rank(min)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        let mut c = Config::default();
        c.vault_hosts = vec!["vault.example.com".into()];
        c.expected_countries = vec!["JP".into()];
        c
    }

    #[test]
    fn shell_in_vaultwarden_is_critical() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let line = r#"{"process_exec":{"process":{"binary":"/bin/sh","arguments":"-c id","pod":{"namespace":"vaultwarden","name":"vaultwarden-0","container":{"name":"vaultwarden"}}},"parent":{"binary":"/vaultwarden"}},"time":"x"}"#;
        let ev = d.parse_tetragon(&c, line, now_secs()).unwrap();
        let a = d.ingest(&c, ev, true).expect("alert");
        assert_eq!(a.severity, "critical");
        assert!(a.text.contains("vaultwarden/vaultwarden-0"));
    }

    #[test]
    fn entrypoint_shell_is_ignored() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let line = r#"{"process_exec":{"process":{"binary":"/bin/sh","arguments":"/start.sh","pod":{"namespace":"vaultwarden","name":"vaultwarden-0","container":{"name":"vaultwarden"}}},"parent":{"binary":"/usr/bin/containerd-shim-runc-v2"}}}"#;
        let ev = d.parse_tetragon(&c, line, now_secs()).unwrap();
        assert!(d.ingest(&c, ev, true).is_none());
    }

    #[test]
    fn unwatched_namespace_dropped() {
        let c = cfg();
        let d = Detector::new(&c);
        let line = r#"{"process_exec":{"process":{"binary":"/bin/sh","pod":{"namespace":"immich","name":"x"}},"parent":{"binary":"/x"}}}"#;
        assert!(d.parse_tetragon(&c, line, now_secs()).is_none());
    }

    #[test]
    fn sandbox_egress_and_dns() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let mk = |addr: &str, port: u16| {
            format!(
                r#"{{"process_kprobe":{{"process":{{"binary":"/app","pod":{{"namespace":"qa-demo","name":"demo-1","container":{{"name":"app"}}}}}},"parent":{{"binary":"/x"}},"function_name":"security_socket_connect","args":[{{"sock_arg":{{}}}},{{"sockaddr_arg":{{"family":"AF_INET","addr":"{addr}","port":{port}}}}}]}}}}"#
            )
        };
        let ev = d
            .parse_tetragon(&c, &mk("10.43.0.10", 53), now_secs())
            .unwrap();
        assert!(d.ingest(&c, ev, true).is_none(), "cluster DNS is fine");
        let ev = d
            .parse_tetragon(&c, &mk("45.1.2.3", 4444), now_secs())
            .unwrap();
        let a = d.ingest(&c, ev, true).expect("C2 alert");
        assert_eq!(a.severity, "critical");
        let ev = d
            .parse_tetragon(&c, &mk("10.42.0.5", 5432), now_secs())
            .unwrap();
        assert_eq!(d.ingest(&c, ev, true).unwrap().severity, "high");
    }

    #[test]
    fn brute_force_and_cooldown() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let line = "[2026-12-08 10:00:00.000][vaultwarden::api::identity][ERROR] Username or password is incorrect. Try again. IP: 203.0.113.9. Username: a@b.c.";
        let mut alerts = 0;
        for _ in 0..12 {
            let ev = d
                .parse_vaultwarden(line, "vaultwarden-0", now_secs())
                .unwrap();
            assert_eq!(ev.ip, "203.0.113.9");
            if d.ingest(&c, ev, true).is_some() {
                alerts += 1;
            }
        }
        assert_eq!(alerts, 1, "fires once, then cooldown");
    }

    #[test]
    fn login_from_new_country_via_traefik_correlation() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let t = r#"{"RequestHost":"vault.example.com","RequestPath":"/identity/connect/token","DownstreamStatus":200,"ClientHost":"10.42.0.9","request_Cf-Connecting-Ip":"198.51.100.4","request_Cf-Ipcountry":"RU","ServiceName":"vaultwarden-vaultwarden-80@kubernetes"}"#;
        let ev = d.parse_traefik(&c, t, now_secs()).unwrap();
        assert_eq!(ev.ip, "198.51.100.4");
        d.ingest(&c, ev, true);
        let line = "[vaultwarden::api::identity][INFO] User a@b.c logged in successfully. IP: 198.51.100.4";
        let ev = d
            .parse_vaultwarden(line, "vaultwarden-0", now_secs())
            .unwrap();
        let a = d.ingest(&c, ev, true).unwrap();
        assert_eq!(a.severity, "high");
        assert!(a.text.contains("RU"));
    }

    #[test]
    fn admin_path_is_critical() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let t = r#"{"RequestHost":"vault.example.com","RequestPath":"/admin","DownstreamStatus":401,"request_Cf-Connecting-Ip":"192.0.2.1"}"#;
        let ev = d.parse_traefik(&c, t, now_secs()).unwrap();
        assert_eq!(d.ingest(&c, ev, true).unwrap().rule, "admin-access");
    }

    #[test]
    fn probe_paths_flagged() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let t = r#"{"RequestHost":"demo.example.com","RequestPath":"/.env","DownstreamStatus":404,"request_Cf-Connecting-Ip":"192.0.2.7"}"#;
        let ev = d.parse_traefik(&c, t, now_secs()).unwrap();
        assert_eq!(d.ingest(&c, ev, true).unwrap().rule, "path-scan");
    }

    #[test]
    fn file_access_parsed() {
        let c = cfg();
        let mut d = Detector::new(&c);
        let line = r#"{"process_kprobe":{"process":{"binary":"/bin/busybox","pod":{"namespace":"vaultwarden","name":"vaultwarden-0","container":{"name":"vaultwarden"}}},"parent":{"binary":"/bin/sh"},"function_name":"security_file_permission","args":[{"file_arg":{"path":"/data/db.sqlite3"}},{"int_arg":4}]}}"#;
        let ev = d.parse_tetragon(&c, line, now_secs()).unwrap();
        assert_eq!(d.ingest(&c, ev, true).unwrap().rule, "sensitive-file");
    }
}
