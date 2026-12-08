//! Tiny in-cluster Kubernetes REST client (service-account auth), no SDK.

use serde_json::Value;

const SA: &str = "/var/run/secrets/kubernetes.io/serviceaccount";

#[derive(Clone)]
pub struct Kube {
    http: reqwest::Client,
    base: String,
}

impl Kube {
    pub fn in_cluster() -> Result<Self, String> {
        let host = std::env::var("KUBERNETES_SERVICE_HOST")
            .map_err(|_| "not running in a cluster".to_string())?;
        let port = std::env::var("KUBERNETES_SERVICE_PORT").unwrap_or_else(|_| "443".into());
        let ca = std::fs::read(format!("{SA}/ca.crt")).map_err(|e| format!("ca.crt: {e}"))?;
        let cert = reqwest::Certificate::from_pem(&ca).map_err(|e| e.to_string())?;
        let http = reqwest::Client::builder()
            .add_root_certificate(cert)
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host
        };
        Ok(Self {
            http,
            base: format!("https://{host}:{port}"),
        })
    }

    fn token() -> String {
        // Projected tokens rotate: read on every call.
        std::fs::read_to_string(format!("{SA}/token"))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    pub async fn req(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        content_type: &str,
    ) -> Result<Value, String> {
        let mut r = self
            .http
            .request(method.clone(), format!("{}{}", self.base, path))
            .bearer_auth(Self::token());
        if let Some(b) = body {
            r = r.header("Content-Type", content_type).body(b.to_string());
        }
        let resp = r
            .send()
            .await
            .map_err(|e| format!("k8s {method} {path}: {e}"))?;
        let code = resp.status();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if code.is_success() {
            Ok(v)
        } else {
            Err(format!(
                "k8s {method} {path}: {code} {}",
                v["message"].as_str().unwrap_or("")
            ))
        }
    }

    pub async fn get(&self, path: &str) -> Result<Value, String> {
        self.req(reqwest::Method::GET, path, None, "").await
    }
    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.req(reqwest::Method::POST, path, Some(body), "application/json")
            .await
    }
    pub async fn merge_patch(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.req(
            reqwest::Method::PATCH,
            path,
            Some(body),
            "application/merge-patch+json",
        )
        .await
    }
    pub async fn delete(&self, path: &str) -> Result<Value, String> {
        self.req(reqwest::Method::DELETE, path, None, "").await
    }
}

/// "2026-12-08T10:00:00Z" → unix seconds (Kubernetes always emits UTC with 'Z').
pub fn parse_rfc3339(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    // days_from_civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + se).ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc3339() {
        assert_eq!(super::parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            super::parse_rfc3339("2026-12-08T10:00:00Z"),
            Some(1_796_724_000)
        );
    }
}
