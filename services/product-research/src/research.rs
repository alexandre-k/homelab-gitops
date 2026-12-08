//! The research pipeline shared by the web UI, the REST API and the MCP tools:
//!   1. plan     — the local LLM decomposes the request into search queries
//!   2. search   — pluggable backends (searxng / brave / mcp) with fallback
//!   3. read     — optionally fetch the top pages (deeper = more pages)
//!   4. synthesize — structured JSON: products, specs, pros/cons, price tiers,
//!      recommendation; rendered to Markdown for export
//!
//! Progress is reported as JSON events (UI: SSE, MCP: notifications/progress).

use crate::llm::{Llm, Tokens, extract_json};
use crate::search::{Hit, Search};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::{Semaphore, mpsc};

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ResearchRequest {
    pub query: String,
    #[serde(default)]
    pub category: String,
    #[serde(default, deserialize_with = "str_or_list")]
    pub criteria: Vec<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub depth: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct CompareRequest {
    #[serde(deserialize_with = "str_or_list")]
    pub items: Vec<String>,
    #[serde(default, deserialize_with = "str_or_list")]
    pub criteria: Vec<String>,
    #[serde(default)]
    pub model: String,
}

/// Accept ["a","b"] or "a, b" (forms, MCP clients that flatten arrays).
fn str_or_list<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(match v {
        Value::Array(a) => a
            .into_iter()
            .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) => s
            .split([',', '\n'])
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect(),
        _ => vec![],
    })
}

impl ResearchRequest {
    pub fn normalize(&mut self) -> Result<(), String> {
        self.query = self.query.trim().chars().take(500).collect();
        if self.query.len() < 3 {
            return Err("query is required".into());
        }
        self.category = self.category.trim().chars().take(100).collect();
        self.criteria.truncate(12);
        self.depth = match self.depth.as_str() {
            "quick" | "deep" => self.depth.clone(),
            _ => "standard".into(),
        };
        Ok(())
    }
}
impl CompareRequest {
    pub fn normalize(&mut self) -> Result<(), String> {
        self.items.retain(|i| !i.trim().is_empty());
        self.items.truncate(6);
        if self.items.len() < 2 {
            return Err("items needs at least 2 products".into());
        }
        self.criteria.truncate(12);
        Ok(())
    }
}

pub type ProgressTx = mpsc::UnboundedSender<Value>;

fn progress(tx: &Option<ProgressTx>, pct: u8, stage: &str, msg: impl Into<String>) {
    if let Some(tx) = tx {
        let _ =
            tx.send(json!({"type": "progress", "pct": pct, "stage": stage, "message": msg.into()}));
    }
}

pub struct Outcome {
    pub report: Value,
    pub markdown: String,
    pub tokens: Tokens,
    pub model: String,
}

pub struct Engine {
    pub llm: Llm,
    pub search: Search,
    /// Bounds concurrent pipelines: protects the LLM box and keeps pod RSS flat.
    pub slots: Arc<Semaphore>,
}

const SYSTEM: &str = "You are a meticulous, neutral product research analyst. You only state facts supported by the provided sources or widely known specifications, you flag uncertainty, and you never invent prices, model numbers or URLs. Respond in the language of the user's request.";

fn n_queries(depth: &str) -> usize {
    match depth {
        "quick" => 2,
        "deep" => 6,
        _ => 4,
    }
}
fn n_pages(depth: &str) -> usize {
    match depth {
        "quick" => 0,
        "deep" => 5,
        _ => 2,
    }
}
fn max_tokens(depth: &str) -> u32 {
    match depth {
        "quick" => 1400,
        "deep" => 3200,
        _ => 2200,
    }
}

const REPORT_SCHEMA: &str = r#"{
  "title": "short report title",
  "summary": "3-5 sentence executive summary",
  "criteria": ["criteria actually used to compare"],
  "products": [{
    "name": "exact product/model name",
    "price_tier": "budget | mid | premium",
    "price_estimate": "typical street price with currency, or 'unknown'",
    "specs": {"Spec name": "value"},
    "pros": ["..."], "cons": ["..."],
    "best_for": "who should buy it",
    "score": 0-10,
    "sources": [source numbers]
  }],
  "price_tiers": {"budget": "what you get / best pick", "mid": "...", "premium": "..."},
  "recommendation": {"pick": "product name", "reasoning": "why, tied to the criteria", "alternatives": [{"name": "...", "when": "choose this if ..."}]},
  "caveats": ["data gaps, regional availability, things to verify before buying"]
}"#;

impl Engine {
    pub async fn research(
        &self,
        mut req: ResearchRequest,
        tx: Option<ProgressTx>,
    ) -> Result<Outcome, String> {
        req.normalize()?;
        let _slot = self.acquire(&tx).await?;
        let model = self.llm.resolve_model(&req.model).await?;
        let mut tokens = Tokens::default();
        progress(&tx, 5, "plan", format!("Planning research with {model}"));

        let crit = if req.criteria.is_empty() {
            "the criteria most buyers care about".to_string()
        } else {
            req.criteria.join(", ")
        };
        let plan_prompt = format!(
            "Product research request: \"{}\"{}\nComparison criteria: {crit}\n\nReturn JSON {{\"queries\": [...], \"candidates\": [...]}} with {} diverse web search queries (specs, expert reviews, owner complaints, current prices, comparisons) and up to 6 candidate product names worth comparing.",
            req.query,
            if req.category.is_empty() {
                String::new()
            } else {
                format!(" (category: {})", req.category)
            },
            n_queries(&req.depth)
        );
        let mut queries: Vec<String> = Vec::new();
        let mut candidates: Vec<String> = Vec::new();
        match self.llm.chat(&model, SYSTEM, &plan_prompt, 500, true).await {
            Ok((text, t)) => {
                tokens.add(t);
                if let Some(v) = extract_json(&text) {
                    queries = strings(&v["queries"]);
                    candidates = strings(&v["candidates"]);
                }
            }
            Err(e) => return Err(format!("LLM unavailable: {e}")),
        }
        if queries.is_empty() {
            queries = vec![
                format!("best {} {}", req.query, req.category),
                format!("{} review", req.query),
                format!("{} specs comparison", req.query),
                format!("{} price", req.query),
            ];
        }
        queries.truncate(n_queries(&req.depth));
        let ctx = self.gather(&queries, &req.depth, &tx).await;

        progress(
            &tx,
            70,
            "synthesize",
            "Synthesizing comparison and recommendation",
        );
        let prompt = format!(
            "Research request: \"{}\"{}\nCriteria: {crit}\nCandidate products from planning: {}\n\n{}\n\nUsing the sources above (cite them by number), produce a buying guide as a single JSON object with exactly this shape:\n{REPORT_SCHEMA}\nCompare 3-6 products when the request is open-ended. Use 'unknown' rather than guessing.",
            req.query,
            if req.category.is_empty() {
                String::new()
            } else {
                format!(" (category: {})", req.category)
            },
            if candidates.is_empty() {
                "none".to_string()
            } else {
                candidates.join(", ")
            },
            ctx.prompt_block,
        );
        let (report, t) = self
            .synthesize(&model, &prompt, max_tokens(&req.depth))
            .await?;
        tokens.add(t);
        Ok(self.finish(
            report,
            "research",
            &req.query,
            &req.category,
            &req.depth,
            &model,
            ctx,
            tokens,
            &tx,
        ))
    }

    pub async fn compare(
        &self,
        mut req: CompareRequest,
        tx: Option<ProgressTx>,
    ) -> Result<Outcome, String> {
        req.normalize()?;
        let _slot = self.acquire(&tx).await?;
        let model = self.llm.resolve_model(&req.model).await?;
        progress(
            &tx,
            5,
            "plan",
            format!("Comparing {} products with {model}", req.items.len()),
        );
        let mut queries: Vec<String> = req
            .items
            .iter()
            .map(|i| format!("{i} specs review"))
            .collect();
        queries.push(format!("{} vs {}", req.items[0], req.items[1]));
        let ctx = self.gather(&queries, "standard", &tx).await;
        let crit = if req.criteria.is_empty() {
            "the criteria most buyers care about".to_string()
        } else {
            req.criteria.join(", ")
        };
        progress(&tx, 70, "synthesize", "Building side-by-side comparison");
        let prompt = format!(
            "Compare these products side by side: {}\nCriteria: {crit}\n\n{}\n\nReturn a single JSON object with exactly this shape (one entry in \"products\" per product above, same order, aligned spec names so they form a table):\n{REPORT_SCHEMA}",
            req.items.join(" | "),
            ctx.prompt_block
        );
        let (report, tokens) = self.synthesize(&model, &prompt, 2400).await?;
        let q = req.items.join(" vs ");
        Ok(self.finish(
            report, "compare", &q, "", "standard", &model, ctx, tokens, &tx,
        ))
    }

    async fn acquire(
        &self,
        tx: &Option<ProgressTx>,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
        if self.slots.available_permits() == 0 {
            progress(tx, 1, "queue", "Waiting for a free research slot");
        }
        tokio::time::timeout(
            std::time::Duration::from_secs(600),
            self.slots.clone().acquire_owned(),
        )
        .await
        .map_err(|_| "server busy, try again later".to_string())?
        .map_err(|_| "shutting down".to_string())
    }

    async fn gather(&self, queries: &[String], depth: &str, tx: &Option<ProgressTx>) -> Gathered {
        let mut sources: Vec<Hit> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let backends = self.search.configured().join(", ");
        for (i, q) in queries.iter().enumerate() {
            progress(
                tx,
                10 + (40 * i / queries.len().max(1)) as u8,
                "search",
                format!("Searching: {q}"),
            );
            let (hits, errs) = self.search.search(q, 6).await;
            errors.extend(errs);
            for h in hits {
                if !h.url.is_empty() && sources.iter().any(|s| s.url == h.url) {
                    continue;
                }
                sources.push(h);
            }
        }
        sources.truncate(24);
        let mut pages: Vec<(usize, String)> = Vec::new();
        if self.search.fetch_pages {
            for (idx, s) in sources
                .iter()
                .enumerate()
                .filter(|(_, s)| s.url.starts_with("http"))
                .take(n_pages(depth))
            {
                progress(tx, 55, "read", format!("Reading {}", s.url));
                if let Ok(t) = self.search.fetch_text(&s.url, 2500).await
                    && t.len() > 200
                {
                    pages.push((idx, t));
                }
            }
        }
        let mut block = String::new();
        if sources.is_empty() {
            block.push_str("NO LIVE SOURCES were available (search backends unconfigured or failing). Rely on well-established knowledge only, mark every price as 'unknown', and add a caveat that the report was produced without live data.");
        } else {
            block.push_str("SOURCES:\n");
            for (i, s) in sources.iter().enumerate() {
                block.push_str(&format!(
                    "[{}] {} — {}\n    {}\n",
                    i + 1,
                    s.title,
                    s.url,
                    s.snippet
                ));
            }
            for (idx, text) in &pages {
                block.push_str(&format!("\nEXCERPT from [{}]:\n{}\n", idx + 1, text));
            }
        }
        if !errors.is_empty() {
            progress(
                tx,
                60,
                "search",
                format!("Search fallbacks: {}", errors.join("; ")),
            );
        }
        Gathered {
            sources,
            errors,
            backends,
            prompt_block: block,
        }
    }

    async fn synthesize(
        &self,
        model: &str,
        prompt: &str,
        max_tokens: u32,
    ) -> Result<(Value, Tokens), String> {
        let (text, mut tokens) = self
            .llm
            .chat(model, SYSTEM, prompt, max_tokens, true)
            .await?;
        if let Some(v) = extract_json(&text).filter(|v| v.is_object()) {
            return Ok((v, tokens));
        }
        // One repair pass for small models that drift out of JSON.
        let fix = format!(
            "Convert the following into ONE valid JSON object with this shape, output JSON only:\n{REPORT_SCHEMA}\n\nTEXT:\n{}",
            text.chars().take(6000).collect::<String>()
        );
        let (text2, t2) = self
            .llm
            .chat(
                model,
                "You convert text to strict JSON.",
                &fix,
                max_tokens,
                true,
            )
            .await?;
        tokens.add(t2);
        Ok((
            extract_json(&text2)
                .filter(|v| v.is_object())
                .unwrap_or_else(
                    || json!({"title": "Research notes", "summary": text, "products": []}),
                ),
            tokens,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self,
        mut report: Value,
        kind: &str,
        query: &str,
        category: &str,
        depth: &str,
        model: &str,
        ctx: Gathered,
        tokens: Tokens,
        tx: &Option<ProgressTx>,
    ) -> Outcome {
        report["meta"] = json!({
            "kind": kind, "query": query, "category": category, "depth": depth, "model": model,
            "generated_at": crate::db::now(),
            "search_backends": ctx.backends, "search_errors": ctx.errors,
            "live_sources": !ctx.sources.is_empty(),
            "sources": ctx.sources.iter().enumerate().map(|(i, s)| json!({"n": i + 1, "title": s.title, "url": s.url, "backend": s.backend})).collect::<Vec<_>>(),
            "tokens": {"prompt": tokens.prompt, "completion": tokens.completion},
        });
        let markdown = to_markdown(&report);
        progress(tx, 100, "done", "Report ready");
        Outcome {
            report,
            markdown,
            tokens,
            model: model.into(),
        }
    }
}

struct Gathered {
    sources: Vec<Hit>,
    errors: Vec<String>,
    backends: String,
    prompt_block: String,
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.trim().to_string()),
                Value::Object(o) => o.get("name").and_then(Value::as_str).map(String::from),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) if !s.is_empty() => vec![s.clone()],
        _ => vec![],
    }
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        o => o.to_string(),
    }
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

/// Markdown export of a report (also what MCP tools return as text).
pub fn to_markdown(r: &Value) -> String {
    let mut md = String::new();
    let title = r["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("Product research");
    md.push_str(&format!("# {title}\n\n"));
    let m = &r["meta"];
    if !m.is_null() {
        md.push_str(&format!(
            "_Query: {} · model `{}` · depth {} · {} sources_\n\n",
            text(&m["query"]),
            text(&m["model"]),
            text(&m["depth"]),
            m["sources"].as_array().map_or(0, Vec::len)
        ));
        if m["live_sources"] == false {
            md.push_str(
                "> ⚠️ Generated **without live web sources**. Verify prices and availability.\n\n",
            );
        }
    }
    let summary = text(&r["summary"]);
    if !summary.is_empty() {
        md.push_str(&format!("{summary}\n\n"));
    }
    let rec = &r["recommendation"];
    if !rec.is_null() {
        md.push_str(&format!(
            "## Recommendation: {}\n\n{}\n\n",
            text(&rec["pick"]),
            text(&rec["reasoning"])
        ));
        for a in rec["alternatives"].as_array().into_iter().flatten() {
            md.push_str(&format!(
                "- **{}**: {}\n",
                text(&a["name"]),
                text(&a["when"])
            ));
        }
        md.push('\n');
    }
    let products = r["products"].as_array().cloned().unwrap_or_default();
    if !products.is_empty() {
        let mut keys: Vec<String> = Vec::new();
        for p in &products {
            for k in p["specs"].as_object().into_iter().flat_map(|o| o.keys()) {
                if !keys.contains(k) && keys.len() < 14 {
                    keys.push(k.clone());
                }
            }
        }
        md.push_str("## Comparison\n\n| | ");
        md.push_str(
            &products
                .iter()
                .map(|p| cell(&text(&p["name"])))
                .collect::<Vec<_>>()
                .join(" | "),
        );
        md.push_str(" |\n|---|");
        md.push_str(&"---|".repeat(products.len()));
        md.push('\n');
        let mut row = |label: &str, f: &dyn Fn(&Value) -> String| {
            md.push_str(&format!(
                "| **{label}** | {} |\n",
                products
                    .iter()
                    .map(|p| cell(&f(p)))
                    .collect::<Vec<_>>()
                    .join(" | ")
            ));
        };
        row("Price tier", &|p| text(&p["price_tier"]));
        row("Price", &|p| text(&p["price_estimate"]));
        row("Score", &|p| text(&p["score"]));
        for k in &keys {
            row(k, &|p| text(&p["specs"][k.as_str()]));
        }
        row("Best for", &|p| text(&p["best_for"]));
        md.push('\n');
        for p in &products {
            md.push_str(&format!("### {}\n\n", text(&p["name"])));
            for (label, key) in [("Pros", "pros"), ("Cons", "cons")] {
                let items = strings(&p[key]);
                if !items.is_empty() {
                    md.push_str(&format!("**{label}**\n"));
                    for i in items {
                        md.push_str(&format!("- {i}\n"));
                    }
                    md.push('\n');
                }
            }
            let src = strings(&p["sources"]);
            if !src.is_empty() {
                md.push_str(&format!(
                    "Sources: {}\n\n",
                    src.iter()
                        .map(|s| format!("[{s}]"))
                        .collect::<Vec<_>>()
                        .join(" ")
                ));
            }
        }
    }
    if let Some(t) = r["price_tiers"].as_object().filter(|o| !o.is_empty()) {
        md.push_str("## Price tiers\n\n");
        for (k, v) in t {
            md.push_str(&format!("- **{k}**: {}\n", text(v)));
        }
        md.push('\n');
    }
    let caveats = strings(&r["caveats"]);
    if !caveats.is_empty() {
        md.push_str("## Caveats\n\n");
        for c in caveats {
            md.push_str(&format!("- {c}\n"));
        }
        md.push('\n');
    }
    if let Some(src) = m["sources"].as_array().filter(|s| !s.is_empty()) {
        md.push_str("## Sources\n\n");
        for s in src {
            md.push_str(&format!(
                "{}. [{}]({})\n",
                text(&s["n"]),
                cell(&text(&s["title"])),
                text(&s["url"])
            ));
        }
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_renders_table() {
        let r = json!({
            "title": "Best e-readers",
            "summary": "Two good options.",
            "products": [
                {"name": "A|1", "price_tier": "mid", "specs": {"Screen": "7\""}, "pros": ["light"], "cons": [], "sources": [1]},
                {"name": "B", "price_tier": "budget", "specs": {"Screen": "6\"", "Weight": "170 g"}}
            ],
            "recommendation": {"pick": "A|1", "reasoning": "best screen", "alternatives": [{"name": "B", "when": "on a budget"}]},
            "meta": {"query": "e-reader", "model": "m", "depth": "quick", "live_sources": false, "sources": []}
        });
        let md = to_markdown(&r);
        assert!(md.contains("| | A\\|1 | B |"));
        assert!(md.contains("| **Weight** |  | 170 g |"));
        assert!(md.contains("without live web sources"));
    }

    #[test]
    fn criteria_accepts_string_or_list() {
        let r: ResearchRequest =
            serde_json::from_value(json!({"query": "x", "criteria": "battery, weight"})).unwrap();
        assert_eq!(r.criteria, vec!["battery", "weight"]);
        let c: CompareRequest = serde_json::from_value(json!({"items": ["a", "b"]})).unwrap();
        assert_eq!(c.items.len(), 2);
    }
}
