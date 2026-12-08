//! Runtime configuration: a JSON file (ConfigMap) plus two secrets from the environment.

use serde::Deserialize;
use std::net::IpAddr;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen: String,
    pub loki_url: String,
    pub poll_seconds: u64,
    /// Hours of history replayed from Loki at start-up (no alerts) so `security_pulse` is useful immediately.
    pub backfill_hours: u64,
    pub hermes: Hermes,
    pub cooldown_seconds: u64,
    /// Namespaces always under watch (exec / connect / file rules).
    pub protected_namespaces: Vec<String>,
    /// Pod label that marks quick-app sandbox pods.
    pub sandbox_label: String,
    pub vault_hosts: Vec<String>,
    pub expected_countries: Vec<String>,
    pub brute_force: Window,
    pub scan: Scan,
    pub spike_5xx: Window,
    pub suspicious_binaries: String,
    pub exec_allow: Vec<ExecAllow>,
    pub internal_cidrs: Vec<String>,
    /// Per-namespace allowlisted destinations (CIDRs, optionally `cidr:port`); key "*" applies everywhere.
    pub allowed_destinations: std::collections::HashMap<String, Vec<String>>,
    pub quarantine_forbidden_namespaces: Vec<String>,
    pub cloudflare_namespace: String,
    pub state_configmap: String,
    pub namespace: String,
    pub queries: Queries,
    /// owner/name of the GitOps repo (PR merge, EMERGENCY_FREEZE variable).
    pub github_repo: String,
    pub freeze_variable: String,
    pub quarantine_variable: String,
    pub freeze_poll_seconds: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Hermes {
    pub webhook_url: String,
    /// Lowest severity pushed to Hermes ("info" | "warning" | "high" | "critical").
    pub min_severity: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Window {
    pub window_seconds: u64,
    pub threshold: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Scan {
    pub window_seconds: u64,
    pub threshold_4xx: usize,
    pub probe_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExecAllow {
    pub namespace: String,
    pub binary: String,
    #[serde(default)]
    pub parent: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Queries {
    pub tetragon: String,
    pub vaultwarden: String,
    pub traefik: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".into(),
            loki_url: "http://loki.monitoring.svc.cluster.local:3100".into(),
            poll_seconds: 5,
            backfill_hours: 24,
            hermes: Hermes::default(),
            cooldown_seconds: 600,
            protected_namespaces: vec!["vaultwarden".into()],
            sandbox_label: "sandbox.homelab.dev/quick-app".into(),
            vault_hosts: vec![],
            expected_countries: vec![],
            brute_force: Window { window_seconds: 300, threshold: 5 },
            scan: Scan {
                window_seconds: 300,
                threshold_4xx: 30,
                probe_paths: [
                    "/.env", "/.git/", "/wp-login.php", "/wp-admin", "/xmlrpc.php", "/phpmyadmin",
                    "/actuator", "/server-status", "/.aws/", "/cgi-bin/", "/boaform", "/vendor/phpunit",
                ]
                .map(String::from)
                .to_vec(),
            },
            spike_5xx: Window { window_seconds: 300, threshold: 20 },
            suspicious_binaries: r"(^|/)(sh|bash|ash|dash|zsh|ksh|busybox|curl|wget|nc|ncat|netcat|socat|telnet|python[0-9.]*|perl|ruby|php[0-9.]*|node|lua|nmap|ssh|scp|xmrig|minerd)$".into(),
            exec_allow: vec![],
            internal_cidrs: ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10", "169.254.0.0/16", "127.0.0.0/8", "fc00::/7", "fe80::/10", "::1/128"]
                .map(String::from)
                .to_vec(),
            allowed_destinations: Default::default(),
            quarantine_forbidden_namespaces: ["kube-system", "kube-public", "flux-system", "security", "monitoring", "cloudflare", "external-dns", "reloader", "cert-manager", "cnpg-system"]
                .map(String::from)
                .to_vec(),
            cloudflare_namespace: "cloudflare".into(),
            state_configmap: "sec-sentinel-state".into(),
            namespace: "security".into(),
            queries: Queries::default(),
            github_repo: String::new(),
            freeze_variable: "EMERGENCY_FREEZE".into(),
            quarantine_variable: "EMERGENCY_QUARANTINE".into(),
            freeze_poll_seconds: 30,
        }
    }
}

impl Default for Hermes {
    fn default() -> Self {
        Self {
            webhook_url: String::new(),
            min_severity: "high".into(),
        }
    }
}

impl Default for Queries {
    fn default() -> Self {
        Self {
            tetragon: r#"{k8s_namespace_name="kube-system", k8s_container_name="export-stdout"}"#.into(),
            vaultwarden: r#"{k8s_namespace_name="vaultwarden"} |~ "IP: ""#.into(),
            traefik: r#"{k8s_namespace_name="kube-system", k8s_container_name="traefik"} |= "RequestHost""#.into(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let path = std::env::var("SENTINEL_CONFIG")
            .unwrap_or_else(|_| "/etc/sec-sentinel/config.json".into());
        match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{path}: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{path}: {e}")),
        }
    }

    pub fn is_internal(&self, ip: &IpAddr) -> bool {
        self.internal_cidrs.iter().any(|c| cidr_contains(c, ip))
    }

    pub fn is_allowed_dest(&self, namespace: &str, ip: &IpAddr, port: u16) -> bool {
        let check = |rules: &Vec<String>| {
            rules.iter().any(|r| match r.rsplit_once(':') {
                // "cidr:port" — IPv6 CIDRs contain ':' too, so only treat a numeric suffix after '/' as a port
                Some((c, p)) if c.contains('/') && p.parse::<u16>().is_ok() => {
                    p.parse::<u16>() == Ok(port) && cidr_contains(c, ip)
                }
                _ => cidr_contains(r, ip),
            })
        };
        self.allowed_destinations.get("*").is_some_and(check)
            || self.allowed_destinations.get(namespace).is_some_and(check)
    }
}

pub fn severity_rank(s: &str) -> u8 {
    match s {
        "critical" => 4,
        "high" => 3,
        "warning" => 2,
        _ => 1,
    }
}

/// `cidr` like "10.0.0.0/8" or a bare address.
pub fn cidr_contains(cidr: &str, ip: &IpAddr) -> bool {
    let (net, bits) = match cidr.split_once('/') {
        Some((n, b)) => (n, b.parse::<u32>().ok()),
        None => (cidr, None),
    };
    let Ok(net) = net.parse::<IpAddr>() else {
        return false;
    };
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(a)) => {
            let bits = bits.unwrap_or(32).min(32);
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            (u32::from(n) & mask) == (u32::from(*a) & mask)
        }
        (IpAddr::V6(n), IpAddr::V6(a)) => {
            let bits = bits.unwrap_or(128).min(128);
            let mask = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - bits)
            };
            (u128::from(n) & mask) == (u128::from(*a) & mask)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidrs() {
        let ip: IpAddr = "10.42.1.7".parse().unwrap();
        assert!(cidr_contains("10.0.0.0/8", &ip));
        assert!(!cidr_contains("192.168.0.0/16", &ip));
        assert!(cidr_contains("10.42.1.7", &ip));
        let v6: IpAddr = "fd00::1".parse().unwrap();
        assert!(cidr_contains("fc00::/7", &v6));
    }

    #[test]
    fn allowlist_with_port() {
        let mut c = Config::default();
        c.allowed_destinations
            .insert("vaultwarden".into(), vec!["1.2.3.0/24:443".into()]);
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        assert!(c.is_allowed_dest("vaultwarden", &ip, 443));
        assert!(!c.is_allowed_dest("vaultwarden", &ip, 80));
        assert!(!c.is_allowed_dest("other", &ip, 443));
    }
}
