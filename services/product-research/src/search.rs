//! Pluggable web search with graceful fallback: SEARCH_BACKENDS (in order) from
//! searxng (self-hosted JSON API), brave (Brave Search API) and mcp (any MCP server
//! exposing a search tool over Streamable HTTP). Unconfigured or failing backends
//! are skipped; with none left the pipeline runs on model knowledge and says so.

use crate::config::Config;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub backend: String,
}

#[derive(Clone)]
pub struct Search {
    order: Vec<String>,
    searxng: Option<String>,
    brave_key: Option<String>,
    mcp_url: Option<String>,
    mcp_token: Option<String>,
    mcp_tool: String,
    pub fetch_pages: bool,
    http: reqwest::Client,
}

impl Search {
    pub fn new(cfg: &Config) -> Self {
        Search {
            order: cfg.search_backends.clone(),
            searxng: cfg
                .searxng_url
                .clone()
                .map(|u| u.trim_end_matches('/').to_string()),
            brave_key: cfg.brave_api_key.clone(),
            mcp_url: cfg.mcp_search_url.clone(),
            mcp_token: cfg.mcp_search_token.clone(),
            mcp_tool: cfg.mcp_search_tool.clone(),
            fetch_pages: cfg.fetch_pages,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .connect_timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::limited(3))
                .pool_max_idle_per_host(1)
                .user_agent(concat!(
                    "Mozilla/5.0 (compatible; product-research/",
                    env!("CARGO_PKG_VERSION"),
                    ")"
                ))
                .build()
                .expect("http client"),
        }
    }

    pub fn configured(&self) -> Vec<&str> {
        self.order
            .iter()
            .filter(|b| match b.as_str() {
                "searxng" => self.searxng.is_some(),
                "brave" => self.brave_key.is_some(),
                "mcp" => self.mcp_url.is_some(),
                _ => false,
            })
            .map(String::as_str)
            .collect()
    }

    /// First backend that returns results wins; errors are collected, not fatal.
    pub async fn search(&self, query: &str, n: usize) -> (Vec<Hit>, Vec<String>) {
        let mut errors = Vec::new();
        for b in self.configured() {
            let r = match b {
                "searxng" => self.searxng(query, n).await,
                "brave" => self.brave(query, n).await,
                "mcp" => self.mcp(query, n).await,
                _ => continue,
            };
            match r {
                Ok(h) if !h.is_empty() => return (h, errors),
                Ok(_) => errors.push(format!("{b}: no results")),
                Err(e) => errors.push(format!("{b}: {e}")),
            }
        }
        (vec![], errors)
    }

    async fn searxng(&self, q: &str, n: usize) -> Result<Vec<Hit>, String> {
        let url = self.searxng.as_deref().unwrap_or_default();
        let v: Value = self
            .http
            .get(format!("{url}/search"))
            .query(&[("q", q), ("format", "json"), ("safesearch", "1")])
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| format!("{e} (enable the json format in searxng settings.yml)"))?;
        Ok(v["results"]
            .as_array()
            .into_iter()
            .flatten()
            .take(n)
            .map(|r| {
                hit(
                    r["title"].as_str(),
                    r["url"].as_str(),
                    r["content"].as_str(),
                    "searxng",
                )
            })
            .collect())
    }

    async fn brave(&self, q: &str, n: usize) -> Result<Vec<Hit>, String> {
        let v: Value = self
            .http
            .get("https://api.search.brave.com/res/v1/web/search")
            .query(&[("q", q), ("count", &n.min(20).to_string())])
            .header(
                "X-Subscription-Token",
                self.brave_key.as_deref().unwrap_or_default(),
            )
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        Ok(v["web"]["results"]
            .as_array()
            .into_iter()
            .flatten()
            .take(n)
            .map(|r| {
                hit(
                    r["title"].as_str(),
                    r["url"].as_str(),
                    r["description"].as_str(),
                    "brave",
                )
            })
            .collect())
    }

    /// Minimal MCP client: initialize → notifications/initialized → tools/call.
    async fn mcp(&self, q: &str, n: usize) -> Result<Vec<Hit>, String> {
        let url = self.mcp_url.as_deref().unwrap_or_default();
        let post = |body: Value, session: Option<String>| {
            let mut r = self
                .http
                .post(url)
                .header("Accept", "application/json, text/event-stream")
                .header("MCP-Protocol-Version", crate::mcp::PROTOCOL_VERSION)
                .json(&body);
            if let Some(t) = &self.mcp_token {
                r = r.bearer_auth(t);
            }
            if let Some(s) = session {
                r = r.header("Mcp-Session-Id", s);
            }
            r.send()
        };
        let init = post(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": crate::mcp::PROTOCOL_VERSION, "capabilities": {},
                "clientInfo": {"name": "product-research", "version": env!("CARGO_PKG_VERSION")}}}),
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        let session = init
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        rpc_result(init, 1).await?;
        let _ = post(
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            session.clone(),
        )
        .await;
        let r = post(
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": self.mcp_tool, "arguments": {"query": q, "count": n, "max_results": n}}}),
            session,
        )
        .await
        .map_err(|e| e.to_string())?;
        let res = rpc_result(r, 2).await?;
        if res["isError"].as_bool() == Some(true) {
            return Err(format!("tool error: {}", res["content"][0]["text"]));
        }
        let mut hits = Vec::new();
        for c in res["content"].as_array().into_iter().flatten() {
            let text = c["text"].as_str().unwrap_or("");
            match serde_json::from_str::<Value>(text) {
                Ok(v) => {
                    let arr = v
                        .as_array()
                        .cloned()
                        .or_else(|| v["results"].as_array().cloned())
                        .unwrap_or_default();
                    for r in arr {
                        hits.push(hit(
                            r["title"].as_str(),
                            r["url"].as_str().or(r["link"].as_str()),
                            r["snippet"]
                                .as_str()
                                .or(r["content"].as_str())
                                .or(r["description"].as_str()),
                            "mcp",
                        ));
                    }
                }
                // Plain-text tool output: one hit per block, URL if one is present.
                Err(_) => {
                    for block in text.split("\n\n").filter(|b| !b.trim().is_empty()) {
                        let url = block
                            .split_whitespace()
                            .find(|w| w.starts_with("http"))
                            .unwrap_or("");
                        let title = block.lines().next().unwrap_or("");
                        hits.push(hit(Some(title), Some(url), Some(block), "mcp"));
                    }
                }
            }
        }
        hits.truncate(n);
        Ok(hits)
    }

    /// Fetch a public page and reduce it to text (bounded size; private targets refused).
    pub async fn fetch_text(&self, url: &str, max_chars: usize) -> Result<String, String> {
        let u = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
        if !matches!(u.scheme(), "http" | "https") {
            return Err("only http(s)".into());
        }
        let host = u.host_str().unwrap_or("");
        if host == "localhost"
            || host.ends_with(".local")
            || host.ends_with(".svc")
            || host.contains(".svc.")
            || host.ends_with(".internal")
            || host.ends_with(".lan")
            || host.ends_with(".home.arpa")
        {
            return Err("internal host".into());
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
            && !is_public(&ip)
        {
            return Err("private address".into());
        }
        let r = self.http.get(u).send().await.map_err(|e| e.to_string())?;
        if !r.status().is_success() {
            return Err(r.status().to_string());
        }
        let ct = r
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !ct.is_empty() && !ct.contains("html") && !ct.contains("text") {
            return Err(format!("unsupported content-type {ct}"));
        }
        let mut body = Vec::with_capacity(64 * 1024);
        let mut stream = r.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| e.to_string())?;
            body.extend_from_slice(&chunk);
            if body.len() > 400 * 1024 {
                break;
            }
        }
        let mut t = html_to_text(&String::from_utf8_lossy(&body));
        if t.len() > max_chars {
            let mut cut = max_chars;
            while !t.is_char_boundary(cut) {
                cut -= 1;
            }
            t.truncate(cut);
        }
        Ok(t)
    }
}

fn hit(title: Option<&str>, url: Option<&str>, snippet: Option<&str>, backend: &str) -> Hit {
    let clip = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    Hit {
        title: clip(title.unwrap_or("").trim(), 200),
        url: url.unwrap_or("").trim().to_string(),
        snippet: clip(snippet.unwrap_or("").trim(), 500),
        backend: backend.into(),
    }
}

/// JSON-RPC result from a Streamable HTTP response (JSON or SSE).
async fn rpc_result(r: reqwest::Response, id: i64) -> Result<Value, String> {
    let st = r.status();
    let ct = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let text = r.text().await.map_err(|e| e.to_string())?;
    if !st.is_success() {
        return Err(format!(
            "{st}: {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    let msgs: Vec<Value> = if ct.contains("event-stream") {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|d| serde_json::from_str(d.trim()).ok())
            .collect()
    } else {
        vec![serde_json::from_str(&text).map_err(|e| e.to_string())?]
    };
    let m = msgs
        .into_iter()
        .find(|m| m["id"].as_i64() == Some(id))
        .ok_or("no response for request")?;
    if !m["error"].is_null() {
        return Err(m["error"]["message"]
            .as_str()
            .unwrap_or("rpc error")
            .to_string());
    }
    Ok(m["result"].clone())
}

pub fn is_public(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            !(v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || (o[0] == 100 && (64..128).contains(&o[1])))
        }
        IpAddr::V6(v) => {
            let s = v.segments();
            !(v.is_loopback()
                || v.is_unspecified()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// Crude, allocation-light HTML → text (drops script/style/nav, collapses space).
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 4);
    let lower = html.to_ascii_lowercase();
    let bytes = html.as_bytes();
    let mut i = 0;
    let mut last_space = true;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rest = &lower[i..];
            let mut skipped = false;
            for tag in [
                "script", "style", "noscript", "svg", "nav", "footer", "head",
            ] {
                if rest.starts_with(&format!("<{tag}")) {
                    let close = format!("</{tag}>");
                    i = match rest.find(&close) {
                        Some(p) => i + p + close.len(),
                        None => bytes.len(),
                    };
                    skipped = true;
                    break;
                }
            }
            if !skipped {
                i = match rest.find('>') {
                    Some(p) => i + p + 1,
                    None => bytes.len(),
                };
            }
            if !last_space {
                out.push(' ');
                last_space = true;
            }
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_text() {
        let t = html_to_text(
            "<html><head><title>x</title></head><body><script>var a=1</script><p>Hello&nbsp;<b>world</b></p>\n\n<style>p{}</style>ok</body>",
        );
        assert_eq!(t.trim(), "Hello world ok");
    }

    #[test]
    fn private_ips() {
        assert!(!is_public(&"192.168.8.1".parse().unwrap()));
        assert!(!is_public(&"10.43.0.1".parse().unwrap()));
        assert!(!is_public(&"100.100.1.1".parse().unwrap()));
        assert!(is_public(&"1.1.1.1".parse().unwrap()));
        assert!(!is_public(&"fd00::1".parse().unwrap()));
    }
}
