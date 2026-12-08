//! Shared state, the Loki poll loop and the three triage tools
//! (security_pulse, inspect_connections, quarantine_app) + release.

use crate::alert;
use crate::config::Config;
use crate::detect::{Detector, Kind, SecEvent, now_secs, passes, truncate};
use crate::k8s::{Kube, parse_rfc3339};
use crate::loki;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::Mutex;

pub const QUARANTINE_LABEL: &str = "sec-sentinel.homelab.dev/quarantine";

#[derive(Default)]
pub struct Metrics {
    pub events: AtomicU64,
    pub alerts_sent: AtomicU64,
    pub alerts_failed: AtomicU64,
    pub loki_errors: AtomicU64,
    pub last_poll_ok: AtomicU64,
    pub tetragon_events: AtomicU64,
}

pub struct App {
    pub cfg: Config,
    pub det: Mutex<Detector>,
    pub http: reqwest::Client,
    pub kube: Option<Kube>,
    pub webhook_secret: String,
    pub api_token: String,
    pub metrics: Metrics,
    pub gh: Option<crate::github::Gh>,
    pub matrix: Option<crate::matrix::Matrix>,
    seen_lines: Mutex<HashMap<u64, u128>>,
    last_end: Mutex<HashMap<&'static str, u128>>,
    started: u64,
}

const SOURCES: [&str; 3] = ["tetragon", "vaultwarden", "traefik"];

impl App {
    pub fn new(cfg: Config) -> Self {
        let det = Detector::new(&cfg);
        Self {
            det: Mutex::new(det),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .expect("http client"),
            kube: Kube::in_cluster()
                .map_err(|e| {
                    eprintln!("{{\"level\":\"warn\",\"msg\":\"kubernetes API unavailable: {e}\"}}")
                })
                .ok(),
            webhook_secret: std::env::var("HERMES_WEBHOOK_SECRET").unwrap_or_default(),
            api_token: std::env::var("SENTINEL_API_TOKEN").unwrap_or_default(),
            metrics: Metrics::default(),
            gh: crate::github::Gh::from_env(&cfg.github_repo),
            matrix: crate::matrix::Matrix::from_env(),
            seen_lines: Mutex::new(HashMap::new()),
            last_end: Mutex::new(HashMap::new()),
            started: now_secs(),
            cfg,
        }
    }

    fn query_for(&self, src: &str) -> &str {
        match src {
            "tetragon" => &self.cfg.queries.tetragon,
            "vaultwarden" => &self.cfg.queries.vaultwarden,
            _ => &self.cfg.queries.traefik,
        }
    }

    async fn handle(&self, src: &str, e: &loki::Entry, alerting: bool) {
        let ts = (e.ts_ns / 1_000_000_000) as u64;
        let mut det = self.det.lock().await;
        let ev: Option<SecEvent> = match src {
            "tetragon" => {
                self.metrics.tetragon_events.fetch_add(1, Ordering::Relaxed);
                det.parse_tetragon(&self.cfg, &e.line, ts)
            }
            "vaultwarden" => {
                let pod = e
                    .labels
                    .get("k8s_pod_name")
                    .and_then(Value::as_str)
                    .unwrap_or("vaultwarden");
                det.parse_vaultwarden(&e.line, pod, ts)
            }
            _ => det.parse_traefik(&self.cfg, &e.line, ts),
        };
        let Some(ev) = ev else { return };
        self.metrics.events.fetch_add(1, Ordering::Relaxed);
        let alert = det.ingest(&self.cfg, ev, alerting);
        drop(det);
        if let Some(a) = alert {
            log(
                "alert",
                &json!({"rule": a.rule, "severity": a.severity, "namespace": a.namespace, "pod": a.pod, "ip": a.ip, "text": a.text}),
            );
            if passes(&self.cfg.hermes.min_severity, a.severity) {
                match alert::send(
                    &self.http,
                    &self.cfg.hermes.webhook_url,
                    &self.webhook_secret,
                    &a,
                )
                .await
                {
                    Ok(()) => self.metrics.alerts_sent.fetch_add(1, Ordering::Relaxed),
                    Err(err) => {
                        log("error", &json!({"msg": err}));
                        self.metrics.alerts_failed.fetch_add(1, Ordering::Relaxed)
                    }
                };
            }
        }
    }

    /// Replay history without alerting so pulse has context right after a restart.
    pub async fn backfill(&self) {
        let end = loki::now_ns();
        let start = end - u128::from(self.cfg.backfill_hours) * 3_600_000_000_000;
        for src in SOURCES {
            let mut from = start;
            for _ in 0..10 {
                match loki::query_range(
                    &self.http,
                    &self.cfg.loki_url,
                    self.query_for(src),
                    from,
                    end,
                    5000,
                )
                .await
                {
                    Ok(entries) => {
                        let n = entries.len();
                        for e in &entries {
                            self.handle(src, e, false).await;
                        }
                        match entries.last() {
                            Some(last) if n == 5000 => from = last.ts_ns + 1,
                            _ => break,
                        }
                    }
                    Err(e) => {
                        log("warn", &json!({"msg": format!("backfill {src}: {e}")}));
                        break;
                    }
                }
            }
            self.last_end.lock().await.insert(src, end);
        }
        log(
            "info",
            &json!({"msg": "backfill done", "events": self.det.lock().await.events.len()}),
        );
    }

    /// One poll: every source, overlapping 30 s back to catch late-arriving lines, de-duplicated.
    pub async fn poll(&self) {
        let end = loki::now_ns();
        let mut ok = true;
        for src in SOURCES {
            let prev = self
                .last_end
                .lock()
                .await
                .get(src)
                .copied()
                .unwrap_or(end - 60_000_000_000);
            let start = prev.saturating_sub(30_000_000_000);
            match loki::query_range(
                &self.http,
                &self.cfg.loki_url,
                self.query_for(src),
                start,
                end,
                2000,
            )
            .await
            {
                Ok(entries) => {
                    for e in entries {
                        let key = line_key(src, &e);
                        if self.seen_lines.lock().await.insert(key, e.ts_ns).is_some() {
                            continue;
                        }
                        self.handle(src, &e, true).await;
                    }
                    self.last_end.lock().await.insert(src, end);
                }
                Err(e) => {
                    ok = false;
                    self.metrics.loki_errors.fetch_add(1, Ordering::Relaxed);
                    log("warn", &json!({"msg": format!("poll {src}: {e}")}));
                }
            }
        }
        let cutoff = end.saturating_sub(120_000_000_000);
        self.seen_lines.lock().await.retain(|_, ts| *ts >= cutoff);
        if ok {
            self.metrics
                .last_poll_ok
                .store(now_secs(), Ordering::Relaxed);
        }
    }

    // ------------------------------------------------------------ state
    pub async fn load_state(&self) {
        let Some(k) = &self.kube else { return };
        let path = format!(
            "/api/v1/namespaces/{}/configmaps/{}",
            self.cfg.namespace, self.cfg.state_configmap
        );
        if let Ok(cm) = k.get(&path).await {
            let list = |field: &str| {
                cm["data"][field]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                    .unwrap_or_default()
            };
            let mut det = self.det.lock().await;
            det.seen_ips.extend(list("seen_ips"));
            det.seen_countries.extend(list("seen_countries"));
        }
    }

    pub async fn save_state(&self) {
        let Some(k) = &self.kube else { return };
        let (ips, countries) = {
            let det = self.det.lock().await;
            let mut ips: Vec<_> = det.seen_ips.iter().cloned().collect();
            ips.sort();
            ips.truncate(2000);
            let mut c: Vec<_> = det.seen_countries.iter().cloned().collect();
            c.sort();
            (ips, c)
        };
        let ns = &self.cfg.namespace;
        let name = &self.cfg.state_configmap;
        let data = json!({"seen_ips": serde_json::to_string(&ips).unwrap(), "seen_countries": serde_json::to_string(&countries).unwrap()});
        let path = format!("/api/v1/namespaces/{ns}/configmaps/{name}");
        if k.merge_patch(&path, &json!({"data": data})).await.is_err() {
            let body = json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": name, "namespace": ns}, "data": data});
            if let Err(e) = k
                .post(&format!("/api/v1/namespaces/{ns}/configmaps"), &body)
                .await
            {
                log("warn", &json!({"msg": format!("save state: {e}")}));
            }
        }
    }

    // ------------------------------------------------------------ tools
    pub async fn pulse(&self, hours: u64) -> String {
        let hours = hours.clamp(1, 24);
        let since = now_secs().saturating_sub(hours * 3600);
        let evs: Vec<SecEvent> = self
            .det
            .lock()
            .await
            .events
            .iter()
            .filter(|e| e.ts >= since)
            .cloned()
            .collect();
        let count = |k: Kind| evs.iter().filter(|e| e.kind == Some(k)).count();
        let flagged = |k: Kind| {
            evs.iter()
                .filter(|e| e.kind == Some(k) && e.flagged)
                .collect::<Vec<_>>()
        };

        let (exec, conn, file) = (
            flagged(Kind::Exec),
            flagged(Kind::Connect),
            flagged(Kind::FileAccess),
        );
        let admin: Vec<_> = evs
            .iter()
            .filter(|e| matches!(e.kind, Some(Kind::AdminAccess | Kind::AdminFailed)))
            .collect();
        let http_flags = flagged(Kind::Http);
        let new_origin = flagged(Kind::LoginOk);
        let mut fail_by_ip: BTreeMap<&str, usize> = BTreeMap::new();
        for e in evs.iter().filter(|e| e.kind == Some(Kind::LoginFailed)) {
            *fail_by_ip.entry(e.ip.as_str()).or_default() += 1;
        }
        let ok_ips: HashSet<&str> = evs
            .iter()
            .filter(|e| e.kind == Some(Kind::LoginOk))
            .map(|e| e.ip.as_str())
            .collect();

        let critical = exec.len()
            + file.len()
            + admin.len()
            + conn.iter().filter(|e| e.severity == "critical").count();
        let high = conn.iter().filter(|e| e.severity == "high").count()
            + new_origin.iter().filter(|e| e.severity == "high").count();
        let mut o = String::new();
        let verdict = if critical > 0 {
            format!("🚨 NOT OK — {critical} critical, {high} high finding(s) in the last {hours}h")
        } else if high > 0 || !http_flags.is_empty() {
            format!(
                "⚠️ ATTENTION — {high} high, {} warning(s) in the last {hours}h",
                http_flags.len()
            )
        } else {
            format!("✅ All clear — no security findings in the last {hours}h")
        };
        let _ = writeln!(o, "{verdict}\n");

        let _ = writeln!(
            o,
            "Vaultwarden: {} successful login(s) from {} IP(s), {} failed{}; {} new-origin login(s); {} /admin hit(s).",
            count(Kind::LoginOk),
            ok_ips.len(),
            count(Kind::LoginFailed),
            if fail_by_ip.is_empty() {
                String::new()
            } else {
                let mut top: Vec<_> = fail_by_ip.into_iter().collect();
                top.sort_by_key(|x| std::cmp::Reverse(x.1));
                format!(
                    " (top: {})",
                    top.iter()
                        .take(3)
                        .map(|(ip, n)| format!("{ip}×{n}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            },
            new_origin.len(),
            admin.len()
        );
        for e in new_origin.iter().take(3) {
            let _ = writeln!(o, "  • login {} from {} {}", e.detail, e.ip, e.country);
        }
        for e in admin.iter().take(3) {
            let _ = writeln!(
                o,
                "  • /admin from {} {} (HTTP {})",
                e.ip, e.country, e.status
            );
        }

        let _ = writeln!(
            o,
            "Runtime (Tetragon): {} unexpected process(es), {} anomalous connection(s), {} sensitive-file access(es).",
            exec.len(),
            conn.len(),
            file.len()
        );
        for e in exec.iter().rev().take(3) {
            let _ = writeln!(
                o,
                "  • exec {}/{}: {} {} (parent {})",
                e.namespace,
                e.pod,
                e.binary,
                truncate(&e.detail, 60),
                e.parent
            );
        }
        for e in conn.iter().rev().take(3) {
            let _ = writeln!(
                o,
                "  • {} {}/{} → {}:{} ({})",
                e.severity,
                e.namespace,
                e.pod,
                e.dest,
                e.port,
                if e.internal { "internal" } else { "external" }
            );
        }
        for e in file.iter().rev().take(3) {
            let _ = writeln!(
                o,
                "  • {}/{}: {} read {}",
                e.namespace, e.pod, e.binary, e.detail
            );
        }

        let mut by_host: BTreeMap<&str, usize> = BTreeMap::new();
        for e in &http_flags {
            *by_host.entry(e.host.as_str()).or_default() += 1;
        }
        let _ = writeln!(
            o,
            "Edge: {} probe/scan/5xx signal(s){}.",
            http_flags.len(),
            if by_host.is_empty() {
                String::new()
            } else {
                format!(
                    " ({})",
                    by_host
                        .iter()
                        .map(|(h, n)| format!("{h}×{n}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        );

        if let Some(k) = &self.kube {
            let _ = writeln!(o, "{}", self.routes_summary(k).await);
            let _ = writeln!(o, "{}", restarts_summary(k, since).await);
            let _ = writeln!(o, "{}", quarantine_summary(k).await);
        }

        let last = self.metrics.last_poll_ok.load(Ordering::Relaxed);
        let teta = self.metrics.tetragon_events.load(Ordering::Relaxed);
        let mut health = format!(
            "Sentinel: last Loki poll {}s ago, {} alert(s) pushed to Hermes, {} failed",
            now_secs().saturating_sub(last),
            self.metrics.alerts_sent.load(Ordering::Relaxed),
            self.metrics.alerts_failed.load(Ordering::Relaxed)
        );
        if teta == 0 && now_secs().saturating_sub(self.started) > 900 {
            health.push_str(" — ⚠️ no Tetragon events received at all: is the sensor running?");
        }
        let _ = writeln!(o, "{health}.");
        o
    }

    async fn routes_summary(&self, k: &Kube) -> String {
        let path = format!(
            "/apis/externaldns.k8s.io/v1alpha1/namespaces/{}/dnsendpoints",
            self.cfg.cloudflare_namespace
        );
        match k.get(&path).await {
            Ok(v) => {
                let hosts: Vec<String> = v["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|i| {
                        i["spec"]["endpoints"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                    })
                    .filter_map(|e| e["dnsName"].as_str().map(String::from))
                    .collect();
                format!(
                    "Cloudflare: {} public route(s): {}.",
                    hosts.len(),
                    hosts.join(", ")
                )
            }
            Err(e) => format!("Cloudflare: routes unavailable ({e})."),
        }
    }

    pub async fn inspect(&self, namespace: &str, pod: &str) -> String {
        let mut o = String::new();
        let det = self.det.lock().await;
        let matches = |e: &SecEvent| {
            e.namespace == namespace
                && (pod.is_empty() || e.pod == pod || e.pod.starts_with(&format!("{pod}-")))
        };
        let mut dests: BTreeMap<String, (usize, bool, bool, String)> = BTreeMap::new();
        let mut execs = Vec::new();
        let mut files = Vec::new();
        for e in det.events.iter().filter(|e| matches(e)) {
            match e.kind {
                Some(Kind::Connect) => {
                    let d = dests.entry(format!("{}:{}", e.dest, e.port)).or_insert((
                        0,
                        e.internal,
                        false,
                        e.binary.clone(),
                    ));
                    d.0 += 1;
                    d.2 |= e.flagged;
                }
                Some(Kind::Exec) => execs.push(e.clone()),
                Some(Kind::FileAccess) => files.push(e.clone()),
                _ => {}
            }
        }
        let open: Vec<String> = det
            .open_conns
            .iter()
            .filter(|((p, _), n)| {
                **n > 0
                    && p.starts_with(&format!("{namespace}/"))
                    && (pod.is_empty() || p.contains(pod))
            })
            .map(|((p, d), n)| {
                format!(
                    "{p} → {d}{}",
                    if *n > 1 {
                        format!(" ×{n}")
                    } else {
                        String::new()
                    }
                )
            })
            .collect();
        drop(det);

        let _ = writeln!(
            o,
            "Connections for {namespace}/{} (Tetragon, last 24h)\n",
            if pod.is_empty() { "*" } else { pod }
        );
        if let Some(k) = &self.kube {
            let _ = writeln!(o, "{}", pod_status(k, namespace, pod).await);
        }
        let _ = writeln!(
            o,
            "Open TCP connections (connect seen, close not yet seen): {}",
            if open.is_empty() {
                "none".into()
            } else {
                open.len().to_string()
            }
        );
        for l in open.iter().take(20) {
            let _ = writeln!(o, "  • {l}");
        }
        let _ = writeln!(o, "Recent destinations: {}", dests.len());
        let mut d: Vec<_> = dests.into_iter().collect();
        d.sort_by(|a, b| (b.1).2.cmp(&(a.1).2).then((b.1).0.cmp(&(a.1).0)));
        for (dest, (n, internal, flagged, bin)) in d.iter().take(25) {
            let _ = writeln!(
                o,
                "  {} {dest} ×{n} [{}] by {bin}",
                if *flagged { "🚩" } else { "  " },
                if *internal { "internal" } else { "external" }
            );
        }
        let _ = writeln!(
            o,
            "Processes started: {} ({} flagged)",
            execs.len(),
            execs.iter().filter(|e| e.flagged).count()
        );
        for e in execs.iter().rev().take(10) {
            let _ = writeln!(
                o,
                "  {} {} {} (parent {})",
                if e.flagged { "🚩" } else { "  " },
                e.binary,
                truncate(&e.detail, 80),
                e.parent
            );
        }
        if !files.is_empty() {
            let _ = writeln!(o, "Sensitive file access: {}", files.len());
            for e in files.iter().rev().take(10) {
                let _ = writeln!(o, "  🚩 {} → {}", e.binary, e.detail);
            }
        }
        o
    }

    fn confirm_code(&self, ns: &str, deploy: &str, scale_zero: bool, bucket: u64) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.api_token.as_bytes()).expect("hmac");
        mac.update(format!("{ns}/{deploy}/{scale_zero}/{bucket}").as_bytes());
        hex::encode(&mac.finalize().into_bytes()[..4])
    }

    pub async fn quarantine(
        &self,
        ns: &str,
        deploy: &str,
        scale_zero: bool,
        confirm: &str,
    ) -> Result<String, String> {
        self.quarantine_inner(ns, deploy, scale_zero, confirm, false)
            .await
    }

    /// `preauthorized`: the caller already is an explicit, authenticated emergency action
    /// (`!emergency-stop <app>` from an allowed Matrix user, EMERGENCY_QUARANTINE variable).
    pub async fn quarantine_inner(
        &self,
        ns: &str,
        deploy: &str,
        scale_zero: bool,
        confirm: &str,
        preauthorized: bool,
    ) -> Result<String, String> {
        let k = self.kube.as_ref().ok_or("kubernetes API unavailable")?;
        if self
            .cfg
            .quarantine_forbidden_namespaces
            .iter()
            .any(|n| n == ns)
        {
            return Err(format!(
                "refusing to quarantine in protected namespace {ns}"
            ));
        }
        let (kind, obj) = find_workload(k, ns, deploy).await?;
        let selector = obj["spec"]["selector"]["matchLabels"].clone();
        if !selector.is_object() || selector.as_object().is_some_and(|m| m.is_empty()) {
            return Err(format!("{kind} {ns}/{deploy} has no matchLabels selector"));
        }
        let bucket = now_secs() / 600;
        let valid = preauthorized
            || [bucket, bucket.saturating_sub(1)]
                .iter()
                .any(|b| self.confirm_code(ns, deploy, scale_zero, *b) == confirm);
        if !valid {
            let code = self.confirm_code(ns, deploy, scale_zero, bucket);
            return Ok(format!(
                "⚠️ CONFIRMATION REQUIRED — quarantine {kind} {ns}/{deploy}:\n  1. apply a deny-all NetworkPolicy (no ingress, no egress) to pods matching {selector}\n  2. {}\nRe-run with confirm=\"{code}\" within 10 minutes to proceed.",
                if scale_zero {
                    "scale it to 0 and pause Flux for this object (kustomize.toolkit.fluxcd.io/reconcile=disabled)"
                } else {
                    "restart its pods so already-established connections (e.g. a live reverse shell) are cut"
                }
            ));
        }
        let name = policy_name(deploy);
        let policy = json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": {
                "name": name,
                "namespace": ns,
                "labels": {QUARANTINE_LABEL: "true", "app.kubernetes.io/managed-by": "sec-sentinel"},
                "annotations": {"sec-sentinel.homelab.dev/quarantined-at": now_secs().to_string(), "sec-sentinel.homelab.dev/target": format!("{kind}/{deploy}")}
            },
            "spec": {"podSelector": {"matchLabels": selector}, "policyTypes": ["Ingress", "Egress"]}
        });
        match k
            .post(
                &format!("/apis/networking.k8s.io/v1/namespaces/{ns}/networkpolicies"),
                &policy,
            )
            .await
        {
            Ok(_) => {}
            Err(e) if e.contains("409") || e.contains("AlreadyExists") => {}
            Err(e) => return Err(e),
        }
        let mut done = vec![format!("deny-all NetworkPolicy {ns}/{name} applied")];
        let api = if kind == "deployment" {
            "deployments"
        } else {
            "statefulsets"
        };
        let already =
            obj["metadata"]["annotations"]["sec-sentinel.homelab.dev/quarantined-replicas"]
                .is_string();
        if scale_zero && already {
            done.push(format!(
                "{kind} already scaled to 0 by an earlier quarantine"
            ));
        } else if scale_zero {
            let replicas = obj["spec"]["replicas"].as_u64().unwrap_or(1);
            k.merge_patch(
                &format!("/apis/apps/v1/namespaces/{ns}/{api}/{deploy}"),
                &json!({
                    "metadata": {"annotations": {
                        "kustomize.toolkit.fluxcd.io/reconcile": "disabled",
                        "sec-sentinel.homelab.dev/quarantined-replicas": replicas.to_string()
                    }},
                    "spec": {"replicas": 0}
                }),
            )
            .await?;
            done.push(format!(
                "scaled {kind} to 0 (was {replicas}); Flux paused for this object"
            ));
        } else {
            let sel = selector
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect::<Vec<_>>()
                .join(",");
            let pods = k
                .get(&format!(
                    "/api/v1/namespaces/{ns}/pods?labelSelector={}",
                    urlencode(&sel)
                ))
                .await?;
            let mut n = 0;
            for p in pods["items"].as_array().into_iter().flatten() {
                if let Some(pn) = p["metadata"]["name"].as_str()
                    && k.delete(&format!("/api/v1/namespaces/{ns}/pods/{pn}"))
                        .await
                        .is_ok()
                {
                    n += 1;
                }
            }
            done.push(format!(
                "restarted {n} pod(s): new pods start fully isolated"
            ));
        }
        log(
            "quarantine",
            &json!({"namespace": ns, "workload": deploy, "scale_zero": scale_zero}),
        );
        Ok(format!(
            "🛑 QUARANTINED {kind} {ns}/{deploy}:\n  • {}\nIt stays isolated until released: `sec-sentinel release {ns} {deploy}` (or release_quarantine). Investigate first: inspect_connections(\"{ns}\", \"{deploy}\").",
            done.join("\n  • ")
        ))
    }

    pub async fn release(&self, ns: &str, deploy: &str) -> Result<String, String> {
        let k = self.kube.as_ref().ok_or("kubernetes API unavailable")?;
        let mut done = Vec::new();
        match k
            .delete(&format!(
                "/apis/networking.k8s.io/v1/namespaces/{ns}/networkpolicies/{}",
                policy_name(deploy)
            ))
            .await
        {
            Ok(_) => done.push("quarantine NetworkPolicy removed".to_string()),
            Err(e) if e.contains("404") => {
                done.push("no quarantine NetworkPolicy found".to_string())
            }
            Err(e) => return Err(e),
        }
        if let Ok((kind, obj)) = find_workload(k, ns, deploy).await
            && let Some(r) =
                obj["metadata"]["annotations"]["sec-sentinel.homelab.dev/quarantined-replicas"]
                    .as_str()
        {
            let api = if kind == "deployment" {
                "deployments"
            } else {
                "statefulsets"
            };
            let replicas: u64 = r.parse().unwrap_or(1);
            k.merge_patch(
                    &format!("/apis/apps/v1/namespaces/{ns}/{api}/{deploy}"),
                    &json!({
                        "metadata": {"annotations": {"kustomize.toolkit.fluxcd.io/reconcile": null, "sec-sentinel.homelab.dev/quarantined-replicas": null}},
                        "spec": {"replicas": replicas}
                    }),
                )
                .await?;
            done.push(format!(
                "scaled back to {replicas}; Flux reconciliation resumed"
            ));
        }
        log("release", &json!({"namespace": ns, "workload": deploy}));
        Ok(format!("✅ released {ns}/{deploy}: {}", done.join("; ")))
    }
}

pub async fn find_workload(
    k: &Kube,
    ns: &str,
    name: &str,
) -> Result<(&'static str, Value), String> {
    if let Ok(v) = k
        .get(&format!("/apis/apps/v1/namespaces/{ns}/deployments/{name}"))
        .await
    {
        return Ok(("deployment", v));
    }
    k.get(&format!(
        "/apis/apps/v1/namespaces/{ns}/statefulsets/{name}"
    ))
    .await
    .map(|v| ("statefulset", v))
    .map_err(|_| format!("no deployment or statefulset {ns}/{name}"))
}

fn policy_name(deploy: &str) -> String {
    let mut n = format!("sec-sentinel-quarantine-{deploy}");
    n.truncate(63);
    n.trim_end_matches('-').to_string()
}

async fn restarts_summary(k: &Kube, since: u64) -> String {
    let Ok(pods) = k.get("/api/v1/pods").await else {
        return "Pods: unavailable.".into();
    };
    let mut restarted = Vec::new();
    let mut unready = Vec::new();
    for p in pods["items"].as_array().into_iter().flatten() {
        let id = format!(
            "{}/{}",
            p["metadata"]["namespace"].as_str().unwrap_or(""),
            p["metadata"]["name"].as_str().unwrap_or("")
        );
        let phase = p["status"]["phase"].as_str().unwrap_or("");
        for c in p["status"]["containerStatuses"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let finished = c["lastState"]["terminated"]["finishedAt"]
                .as_str()
                .and_then(parse_rfc3339)
                .unwrap_or(0);
            if finished >= since {
                restarted.push(format!(
                    "{id} ({}, {})",
                    c["lastState"]["terminated"]["reason"]
                        .as_str()
                        .unwrap_or("?"),
                    c["restartCount"]
                ));
            }
            if phase == "Running" && c["ready"] == false {
                unready.push(id.clone());
            }
        }
        if phase == "Pending" || phase == "Failed" {
            unready.push(format!("{id} ({phase})"));
        }
    }
    unready.dedup();
    format!(
        "Pods: {} restart(s){}; {} not ready{}.",
        restarted.len(),
        if restarted.is_empty() {
            String::new()
        } else {
            format!(
                " — {}",
                restarted
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
        unready.len(),
        if unready.is_empty() {
            String::new()
        } else {
            format!(
                " — {}",
                unready
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    )
}

async fn quarantine_summary(k: &Kube) -> String {
    match k
        .get(&format!(
            "/apis/networking.k8s.io/v1/networkpolicies?labelSelector={QUARANTINE_LABEL}%3Dtrue"
        ))
        .await
    {
        Ok(v) => {
            let q: Vec<String> = v["items"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|i| {
                    format!(
                        "{}/{}",
                        i["metadata"]["namespace"].as_str().unwrap_or(""),
                        i["metadata"]["annotations"]["sec-sentinel.homelab.dev/target"]
                            .as_str()
                            .unwrap_or("?")
                    )
                })
                .collect();
            if q.is_empty() {
                "Quarantine: none active.".into()
            } else {
                format!("Quarantine: {} active — {}.", q.len(), q.join(", "))
            }
        }
        Err(_) => "Quarantine: unavailable.".into(),
    }
}

async fn pod_status(k: &Kube, ns: &str, pod: &str) -> String {
    let Ok(v) = k.get(&format!("/api/v1/namespaces/{ns}/pods")).await else {
        return String::new();
    };
    let mut o = String::new();
    for p in v["items"].as_array().into_iter().flatten() {
        let name = p["metadata"]["name"].as_str().unwrap_or("");
        if !pod.is_empty() && name != pod && !name.starts_with(&format!("{pod}-")) {
            continue;
        }
        let restarts: u64 = p["status"]["containerStatuses"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["restartCount"].as_u64())
            .sum();
        let _ = writeln!(
            o,
            "Pod {name}: {} on {}, IP {}, restarts {restarts}{}",
            p["status"]["phase"].as_str().unwrap_or("?"),
            p["spec"]["nodeName"].as_str().unwrap_or("?"),
            p["status"]["podIP"].as_str().unwrap_or("-"),
            if p["metadata"]["labels"]["sandbox.homelab.dev/quick-app"] == "true" {
                ", quick-app sandbox"
            } else {
                ""
            }
        );
    }
    o
}

fn line_key(src: &str, e: &loki::Entry) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    e.ts_ns.hash(&mut h);
    e.line.hash(&mut h);
    h.finish()
}

pub fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn log(level: &str, v: &Value) {
    let mut m = v.as_object().cloned().unwrap_or_default();
    m.insert("level".into(), json!(level));
    m.insert("ts".into(), json!(now_secs()));
    println!("{}", Value::Object(m));
}
