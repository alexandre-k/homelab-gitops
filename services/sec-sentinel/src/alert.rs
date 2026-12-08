//! Push alerts to Hermes' webhook adapter (route with `deliver_only: true`, so the
//! text reaches Telegram/Matrix without an LLM round-trip). Signed with Hermes'
//! generic V2 scheme: hex(HMAC-SHA256(secret, "<timestamp>.<body>")).

use crate::detect::{Alert, now_secs};
use hmac::{Hmac, Mac};
use sha2::Sha256;

pub fn sign(secret: &str, ts: u64, body: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(format!("{ts}.{body}").as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub async fn send(
    http: &reqwest::Client,
    url: &str,
    secret: &str,
    alert: &Alert,
) -> Result<(), String> {
    if url.is_empty() || secret.is_empty() {
        return Err("hermes webhook not configured".into());
    }
    let body = serde_json::json!({
        "text": alert.text,
        "severity": alert.severity,
        "rule": alert.rule,
        "namespace": alert.namespace,
        "pod": alert.pod,
        "ip": alert.ip,
    })
    .to_string();
    let ts = now_secs();
    let mut last = String::new();
    for attempt in 0..3u64 {
        let r = http
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-Webhook-Timestamp", ts.to_string())
            .header("X-Webhook-Signature-V2", sign(secret, ts, &body))
            .body(body.clone())
            .send()
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => last = format!("hermes webhook: HTTP {}", resp.status()),
            Err(e) => last = format!("hermes webhook: {e}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(1 + attempt * 2)).await;
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    #[test]
    fn signature_known_answer() {
        // python3: hmac.new(b"secret", b'1700000000.{"a":1}', sha256)
        assert_eq!(
            super::sign("secret", 1_700_000_000, r#"{"a":1}"#),
            "49f24e537407743fa4a0242bb63b94b9a47ee99cbbe071ccd8a22550ae411686"
        );
    }
}
