//! GitHub control-plane client (fine-grained PAT `GH_CONTROL_TOKEN`):
//! PR approve/merge, repository variables (EMERGENCY_FREEZE), auto-merge toggling.

use serde_json::{Value, json};

#[derive(Clone)]
pub struct Gh {
    http: reqwest::Client,
    token: String,
    pub repo: String,
}

pub enum Checks {
    Green,
    Pending(String),
    Failed(String),
}

impl Gh {
    pub fn from_env(repo: &str) -> Option<Self> {
        let token = std::env::var("GH_CONTROL_TOKEN")
            .ok()
            .filter(|t| !t.is_empty() && !t.starts_with("REPLACE_ME"))?;
        if repo.is_empty() {
            return None;
        }
        Some(Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .user_agent("sec-sentinel")
                .build()
                .ok()?,
            token,
            repo: repo.to_string(),
        })
    }

    async fn api(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value), String> {
        let mut r = self
            .http
            .request(method.clone(), format!("https://api.github.com{path}"))
            .bearer_auth(&self.token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r
            .send()
            .await
            .map_err(|e| format!("github {method} {path}: {e}"))?;
        let code = resp.status().as_u16();
        let v = resp.json::<Value>().await.unwrap_or(Value::Null);
        Ok((code, v))
    }

    async fn ok(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, String> {
        let (code, v) = self.api(method.clone(), path, body).await?;
        if (200..300).contains(&code) {
            Ok(v)
        } else {
            Err(format!(
                "github {method} {path}: HTTP {code} {}",
                v["message"].as_str().unwrap_or("")
            ))
        }
    }

    async fn graphql(&self, query: &str, variables: Value) -> Result<Value, String> {
        let v = self
            .ok(
                reqwest::Method::POST,
                "/graphql",
                Some(json!({"query": query, "variables": variables})),
            )
            .await?;
        if let Some(errs) = v.get("errors") {
            return Err(format!("github graphql: {errs}"));
        }
        Ok(v["data"].clone())
    }

    pub async fn get_variable(&self, name: &str) -> Result<Option<String>, String> {
        let (code, v) = self
            .api(
                reqwest::Method::GET,
                &format!("/repos/{}/actions/variables/{name}", self.repo),
                None,
            )
            .await?;
        match code {
            200 => Ok(v["value"].as_str().map(String::from)),
            404 => Ok(None),
            _ => Err(format!(
                "github get variable {name}: HTTP {code} {}",
                v["message"].as_str().unwrap_or("")
            )),
        }
    }

    pub async fn set_variable(&self, name: &str, value: &str) -> Result<(), String> {
        let body = json!({"name": name, "value": value});
        let (code, v) = self
            .api(
                reqwest::Method::PATCH,
                &format!("/repos/{}/actions/variables/{name}", self.repo),
                Some(body.clone()),
            )
            .await?;
        match code {
            200..=299 => Ok(()),
            404 => self
                .ok(
                    reqwest::Method::POST,
                    &format!("/repos/{}/actions/variables", self.repo),
                    Some(body),
                )
                .await
                .map(|_| ()),
            _ => Err(format!(
                "github set variable {name}: HTTP {code} {}",
                v["message"].as_str().unwrap_or("")
            )),
        }
    }

    pub async fn checks(&self, sha: &str) -> Result<Checks, String> {
        let runs = self
            .ok(
                reqwest::Method::GET,
                &format!("/repos/{}/commits/{sha}/check-runs?per_page=100", self.repo),
                None,
            )
            .await?;
        let mut pending = Vec::new();
        let mut failed = Vec::new();
        for r in runs["check_runs"].as_array().into_iter().flatten() {
            let name = r["name"].as_str().unwrap_or("?").to_string();
            match (r["status"].as_str(), r["conclusion"].as_str()) {
                (Some("completed"), Some("success" | "neutral" | "skipped")) => {}
                (Some("completed"), _) => failed.push(name),
                _ => pending.push(name),
            }
        }
        // Legacy commit statuses (some integrations still use them)
        let st = self
            .ok(
                reqwest::Method::GET,
                &format!("/repos/{}/commits/{sha}/status", self.repo),
                None,
            )
            .await?;
        for s in st["statuses"].as_array().into_iter().flatten() {
            let name = s["context"].as_str().unwrap_or("?").to_string();
            match s["state"].as_str() {
                Some("success") => {}
                Some("pending") => pending.push(name),
                _ => failed.push(name),
            }
        }
        Ok(if !failed.is_empty() {
            Checks::Failed(failed.join(", "))
        } else if !pending.is_empty() {
            Checks::Pending(pending.join(", "))
        } else {
            Checks::Green
        })
    }

    /// Approve + squash-merge. Pending checks -> enable auto-merge (GitHub merges when green).
    /// Failed checks or an active freeze refuse unless `force`.
    pub async fn merge_pr(
        &self,
        number: u64,
        force: bool,
        freeze_var: &str,
    ) -> Result<String, String> {
        let repo = &self.repo;
        let pr = self
            .ok(
                reqwest::Method::GET,
                &format!("/repos/{repo}/pulls/{number}"),
                None,
            )
            .await?;
        let title = pr["title"].as_str().unwrap_or("").to_string();
        let url = pr["html_url"].as_str().unwrap_or("").to_string();
        if pr["state"] != "open" {
            return Err(format!(
                "PR #{number} is {}{}",
                pr["state"].as_str().unwrap_or("?"),
                if pr["merged"] == true {
                    " (already merged)"
                } else {
                    ""
                }
            ));
        }
        if pr["draft"] == true {
            return Err(format!("PR #{number} is a draft"));
        }
        if !force
            && self
                .get_variable(freeze_var)
                .await
                .ok()
                .flatten()
                .as_deref()
                == Some("true")
        {
            return Err(format!(
                "{freeze_var} is active: deployments are frozen. `!resume` first, or `!merge {number} --force`."
            ));
        }
        // Approval fails harmlessly if the token's owner authored the PR.
        let approved = self
            .ok(
                reqwest::Method::POST,
                &format!("/repos/{repo}/pulls/{number}/reviews"),
                Some(json!({"event": "APPROVE", "body": "Approved via sec-sentinel"})),
            )
            .await
            .is_ok();
        let sha = pr["head"]["sha"].as_str().unwrap_or("");
        let checks = self.checks(sha).await?;
        let merge_path = format!("/repos/{repo}/pulls/{number}/merge");
        let merge_body = json!({"merge_method": "squash", "sha": sha});
        let head = format!("#{number} “{title}”");
        match (checks, force) {
            (Checks::Green, _) | (_, true) => {
                self.ok(reqwest::Method::PUT, &merge_path, Some(merge_body))
                    .await?;
                Ok(format!(
                    "✅ merged {head} (squash){}{} — {url}",
                    if approved { ", approved" } else { "" },
                    if force { ", FORCED" } else { "" }
                ))
            }
            (Checks::Pending(p), false) => {
                let node = pr["node_id"].as_str().unwrap_or("");
                self.graphql(
                    "mutation($id: ID!) { enablePullRequestAutoMerge(input: {pullRequestId: $id, mergeMethod: SQUASH}) { clientMutationId } }",
                    json!({"id": node}),
                )
                .await?;
                Ok(format!(
                    "⏳ {head}: checks still running ({p}); auto-merge enabled, GitHub merges it when they pass — {url}"
                ))
            }
            (Checks::Failed(f), false) => Err(format!(
                "{head}: checks failed ({f}). Not merged. Use `--force` to override — {url}"
            )),
        }
    }

    /// Turn off GitHub auto-merge on every open PR (Renovate's platformAutomerge included).
    pub async fn disable_all_auto_merge(&self) -> Result<usize, String> {
        let (owner, name) = self
            .repo
            .split_once('/')
            .ok_or("github_repo must be owner/name")?;
        let data = self
            .graphql(
                "query($o: String!, $n: String!) { repository(owner: $o, name: $n) { pullRequests(states: OPEN, first: 100) { nodes { id autoMergeRequest { enabledAt } } } } }",
                json!({"o": owner, "n": name}),
            )
            .await?;
        let mut n = 0;
        for pr in data["repository"]["pullRequests"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if pr["autoMergeRequest"].is_null() {
                continue;
            }
            if self
                .graphql("mutation($id: ID!) { disablePullRequestAutoMerge(input: {pullRequestId: $id}) { clientMutationId } }", json!({"id": pr["id"]}))
                .await
                .is_ok()
            {
                n += 1;
            }
        }
        Ok(n)
    }
}
