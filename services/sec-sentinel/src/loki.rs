//! Minimal Loki query_range client (forward direction, cursor-based).

use serde_json::Value;

pub struct Entry {
    pub ts_ns: u128,
    pub line: String,
    pub labels: serde_json::Map<String, Value>,
}

pub async fn query_range(
    http: &reqwest::Client,
    base: &str,
    query: &str,
    start_ns: u128,
    end_ns: u128,
    limit: usize,
) -> Result<Vec<Entry>, String> {
    let url = format!("{}/loki/api/v1/query_range", base.trim_end_matches('/'));
    let resp = http
        .get(&url)
        .query(&[
            ("query", query.to_string()),
            ("start", start_ns.to_string()),
            ("end", end_ns.to_string()),
            ("limit", limit.to_string()),
            ("direction", "forward".to_string()),
        ])
        .send()
        .await
        .map_err(|e| format!("loki: {e}"))?;
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!(
            "loki {code}: {}",
            body.chars().take(200).collect::<String>()
        ));
    }
    let v: Value = resp.json().await.map_err(|e| format!("loki json: {e}"))?;
    let mut out = Vec::new();
    for stream in v["data"]["result"].as_array().into_iter().flatten() {
        let labels = stream["stream"].as_object().cloned().unwrap_or_default();
        for pair in stream["values"].as_array().into_iter().flatten() {
            let ts_ns = pair[0]
                .as_str()
                .and_then(|t| t.parse::<u128>().ok())
                .unwrap_or(0);
            let line = pair[1].as_str().unwrap_or("").to_string();
            out.push(Entry {
                ts_ns,
                line,
                labels: labels.clone(),
            });
        }
    }
    out.sort_by_key(|e| e.ts_ns);
    Ok(out)
}

pub fn now_ns() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}
