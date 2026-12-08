//! llama-swap / llama-server through the OpenAI-compatible API.
//! `/v1/models` lists configured models; llama-swap's `/running` tells which are loaded.

use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct Llm {
    base: String,
    key: Option<String>,
    http: reqwest::Client,
    pub default_model: String,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Tokens {
    pub prompt: i64,
    pub completion: i64,
}
impl Tokens {
    pub fn total(&self) -> i64 {
        self.prompt + self.completion
    }
    pub fn add(&mut self, o: Tokens) {
        self.prompt += o.prompt;
        self.completion += o.completion;
    }
}

impl Llm {
    pub fn new(base: &str, key: Option<String>, default_model: &str, timeout_secs: u64) -> Self {
        Llm {
            base: base.trim_end_matches('/').into(),
            key,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(timeout_secs))
                .connect_timeout(Duration::from_secs(5))
                .pool_max_idle_per_host(2)
                .build()
                .expect("http client"),
            default_model: default_model.into(),
        }
    }

    fn req(&self, r: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.key {
            Some(k) => r.bearer_auth(k),
            None => r,
        }
    }

    /// [{id, loaded}] from /v1/models (+ /running when llama-swap provides it).
    pub async fn models(&self) -> Result<Vec<Value>, String> {
        let v: Value = self
            .req(
                self.http
                    .get(format!("{}/v1/models", self.base))
                    .timeout(Duration::from_secs(10)),
            )
            .send()
            .await
            .map_err(|e| format!("llama-swap unreachable: {e}"))?
            .error_for_status()
            .map_err(|e| format!("llama-swap /v1/models: {e}"))?
            .json()
            .await
            .map_err(|e| format!("llama-swap /v1/models: {e}"))?;
        let running: Vec<String> = match self
            .req(
                self.http
                    .get(format!("{}/running", self.base))
                    .timeout(Duration::from_secs(5)),
            )
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v["running"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|m| m["model"].as_str().map(String::from))
                .collect(),
            _ => vec![],
        };
        Ok(v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str())
            .map(|id| {
                json!({"id": id, "loaded": running.iter().any(|r| r == id), "default": id == self.default_model})
            })
            .collect())
    }

    /// Resolve "" to DEFAULT_LLM_MODEL, or the first model llama-swap reports.
    pub async fn resolve_model(&self, requested: &str) -> Result<String, String> {
        if !requested.is_empty() {
            return Ok(requested.to_string());
        }
        if !self.default_model.is_empty() {
            return Ok(self.default_model.clone());
        }
        self.models()
            .await?
            .first()
            .and_then(|m| m["id"].as_str().map(String::from))
            .ok_or_else(|| "llama-swap reports no models; set DEFAULT_LLM_MODEL".into())
    }

    /// One chat completion. `json_mode` asks llama-server for a JSON object.
    pub async fn chat(
        &self,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: u32,
        json_mode: bool,
    ) -> Result<(String, Tokens), String> {
        let mut body = json!({
            "model": model,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            "temperature": 0.2,
            "max_tokens": max_tokens,
            "stream": false,
        });
        if json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        let r = self
            .req(self.http.post(format!("{}/v1/chat/completions", self.base)))
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("LLM request failed: {e}"))?;
        let st = r.status();
        let v: Value = r.json().await.map_err(|e| format!("LLM response: {e}"))?;
        if !st.is_success() {
            return Err(format!(
                "LLM {st}: {}",
                v["error"]["message"].as_str().unwrap_or(&v.to_string())
            ));
        }
        let msg = &v["choices"][0]["message"];
        // Reasoning models may put everything in reasoning_content and leave content empty.
        let text = msg["content"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or(msg["reasoning_content"].as_str())
            .unwrap_or("")
            .to_string();
        let t = Tokens {
            prompt: v["usage"]["prompt_tokens"]
                .as_i64()
                .unwrap_or((system.len() + user.len()) as i64 / 4),
            completion: v["usage"]["completion_tokens"]
                .as_i64()
                .unwrap_or(text.len() as i64 / 4),
        };
        Ok((text, t))
    }
}

/// Pull the first JSON object/array out of model output (code fences, chatter,
/// <think> blocks).
pub fn extract_json(text: &str) -> Option<Value> {
    let t = match text.rfind("</think>") {
        Some(i) => &text[i + 8..],
        None => text,
    };
    if let Ok(v) = serde_json::from_str::<Value>(t.trim()) {
        return Some(v);
    }
    for (open, close) in [('{', '}'), ('[', ']')] {
        if let (Some(s), Some(e)) = (t.find(open), t.rfind(close))
            && e > s
            && let Ok(v) = serde_json::from_str::<Value>(&t[s..=e])
        {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::extract_json;

    #[test]
    fn json_extraction() {
        assert_eq!(extract_json("```json\n{\"a\":1}\n```").unwrap()["a"], 1);
        assert_eq!(
            extract_json("<think>{x}</think> sure: [1,2]").unwrap()[1],
            2
        );
        assert!(extract_json("no json here").is_none());
    }
}
