// Research page. Every value from the model or the web is inserted with
// textContent (never innerHTML), so report content cannot inject markup.
"use strict";

const $ = (id) => document.getElementById(id);
let mode = "research";
let current = null; // {id, report, markdown}

function el(tag, text, cls) {
  const e = document.createElement(tag);
  if (text !== undefined && text !== null) e.textContent = String(text);
  if (cls) e.className = cls;
  return e;
}

async function api(path, opts = {}) {
  const r = await fetch(path, {
    ...opts,
    headers: { "Content-Type": "application/json", "X-Requested-With": "pr-ui", ...(opts.headers || {}) },
  });
  const ct = r.headers.get("content-type") || "";
  const body = ct.includes("json") ? await r.json() : await r.text();
  if (!r.ok) throw new Error((body && body.error) || r.statusText);
  return body;
}

function setMode(m) {
  mode = m;
  $("tab-research").setAttribute("aria-selected", m === "research");
  $("tab-compare").setAttribute("aria-selected", m === "compare");
  $("research-fields").hidden = m !== "research";
  $("compare-fields").hidden = m !== "compare";
  $("depth-wrap").hidden = m !== "research";
  $("query").required = m === "research";
  $("run").textContent = m === "research" ? "Run research" : "Compare";
  estimate();
}

async function loadModels() {
  try {
    const d = await api("/ui/api/models");
    const sel = $("model");
    for (const m of d.models || []) {
      const o = el("option", m.id + (m.loaded ? "  ● loaded" : ""));
      o.value = m.id;
      if (m.id === d.default) o.selected = true;
      sel.appendChild(o);
    }
    const s = (d.search_backends || []).join(", ") || "none (LLM knowledge only)";
    $("llm-status").textContent = d.error ? "LLM: " + d.error : `${(d.models || []).length} models · search: ${s}`;
  } catch (e) {
    $("llm-status").textContent = "LLM: " + e.message;
  }
}

async function estimate() {
  const items = $("items").value.split("\n").filter((x) => x.trim()).length;
  const q = new URLSearchParams({ endpoint: mode, depth: $("depth").value, items: String(items) });
  try {
    const d = await api("/ui/api/estimate?" + q);
    $("estimate").textContent = `API price: up to ${d.credits_max} credits (≈ ${d.sat_max} sats). Runs from this page are not billed.`;
  } catch (_) {
    $("estimate").textContent = "";
  }
}

function list(v) {
  if (Array.isArray(v)) return v.map((x) => (typeof x === "object" && x ? x.name || JSON.stringify(x) : String(x)));
  return v ? [String(v)] : [];
}
function txt(v) {
  if (v === null || v === undefined) return "";
  return typeof v === "object" ? JSON.stringify(v) : String(v);
}

function render(rep) {
  const r = rep.report;
  current = rep;
  $("empty").hidden = true;
  $("report").hidden = false;
  $("r-title").textContent = r.title || "Product research";
  const m = r.meta || {};
  $("r-meta").textContent = `${m.query || ""} · model ${m.model || "?"} · depth ${m.depth || "-"} · ${(m.sources || []).length} sources`;
  $("r-warn").hidden = m.live_sources !== false;
  $("r-summary").textContent = txt(r.summary);

  const rec = $("r-rec");
  rec.replaceChildren();
  if (r.recommendation) {
    rec.appendChild(el("h3", "Recommendation: " + txt(r.recommendation.pick)));
    rec.appendChild(el("p", txt(r.recommendation.reasoning)));
    const ul = el("ul");
    for (const a of r.recommendation.alternatives || []) {
      const li = el("li");
      li.appendChild(el("strong", txt(a.name) + ": "));
      li.appendChild(document.createTextNode(txt(a.when)));
      ul.appendChild(li);
    }
    rec.appendChild(ul);
  }

  const products = Array.isArray(r.products) ? r.products : [];
  const table = $("r-table");
  table.replaceChildren();
  if (products.length) {
    const keys = [];
    for (const p of products) for (const k of Object.keys(p.specs || {})) if (!keys.includes(k) && keys.length < 14) keys.push(k);
    const head = el("tr");
    head.appendChild(el("th", ""));
    for (const p of products) head.appendChild(el("th", txt(p.name)));
    const thead = el("thead");
    thead.appendChild(head);
    table.appendChild(thead);
    const tbody = el("tbody");
    const row = (label, f) => {
      const tr = el("tr");
      tr.appendChild(el("th", label));
      for (const p of products) tr.appendChild(el("td", f(p)));
      tbody.appendChild(tr);
    };
    row("Price tier", (p) => txt(p.price_tier));
    row("Price", (p) => txt(p.price_estimate));
    row("Score", (p) => txt(p.score));
    for (const k of keys) row(k, (p) => txt((p.specs || {})[k]));
    row("Best for", (p) => txt(p.best_for));
    table.appendChild(tbody);
  }

  const cards = $("r-products");
  cards.replaceChildren();
  for (const p of products) {
    const c = el("section", null, "card");
    c.appendChild(el("h3", txt(p.name)));
    for (const [label, key] of [["Pros", "pros"], ["Cons", "cons"]]) {
      const items = list(p[key]);
      if (!items.length) continue;
      c.appendChild(el("h4", label));
      const ul = el("ul", null, key);
      for (const i of items) ul.appendChild(el("li", i));
      c.appendChild(ul);
    }
    cards.appendChild(c);
  }

  const tiers = $("r-tiers");
  tiers.replaceChildren();
  if (r.price_tiers && typeof r.price_tiers === "object" && Object.keys(r.price_tiers).length) {
    tiers.appendChild(el("h3", "Price tiers"));
    const ul = el("ul");
    for (const [k, v] of Object.entries(r.price_tiers)) {
      const li = el("li");
      li.appendChild(el("strong", k + ": "));
      li.appendChild(document.createTextNode(txt(v)));
      ul.appendChild(li);
    }
    tiers.appendChild(ul);
  }

  const cav = $("r-caveats");
  cav.replaceChildren();
  const cv = list(r.caveats);
  if (cv.length) {
    cav.appendChild(el("h3", "Caveats"));
    const ul = el("ul");
    for (const c of cv) ul.appendChild(el("li", c));
    cav.appendChild(ul);
  }

  const src = $("r-sources");
  src.replaceChildren();
  if ((m.sources || []).length) {
    src.appendChild(el("h3", "Sources"));
    const ol = el("ol");
    for (const s of m.sources) {
      const li = el("li");
      const safe = /^https?:\/\//i.test(s.url || "");
      const a = el(safe ? "a" : "span", s.title || s.url);
      if (safe) {
        a.href = s.url;
        a.rel = "noopener noreferrer nofollow";
        a.target = "_blank";
      }
      li.appendChild(a);
      ol.appendChild(li);
    }
    src.appendChild(ol);
  }
  $("r-md").textContent = rep.markdown || "";
  $("r-md").hidden = true;
  $("toggle-md").textContent = "Show Markdown";
}

function download(name, type, data) {
  const url = URL.createObjectURL(new Blob([data], { type }));
  const a = el("a");
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function run(ev) {
  ev.preventDefault();
  const body = { kind: mode, criteria: $("criteria").value, model: $("model").value };
  if (mode === "research") {
    Object.assign(body, { query: $("query").value, category: $("category").value, depth: $("depth").value });
  } else {
    body.items = $("items").value.split("\n").map((x) => x.trim()).filter(Boolean);
  }
  $("run").disabled = true;
  $("progress").hidden = false;
  $("log").replaceChildren();
  $("bar-fill").style.width = "0%";
  try {
    const { job_id } = await api("/ui/api/jobs", { method: "POST", body: JSON.stringify(body) });
    const es = new EventSource(`/ui/api/jobs/${encodeURIComponent(job_id)}/events`);
    es.onmessage = (m) => {
      const ev = JSON.parse(m.data);
      if (ev.type === "progress") {
        $("bar-fill").style.width = Math.min(100, ev.pct || 0) + "%";
        $("log").appendChild(el("li", ev.message));
      } else if (ev.type === "result") {
        es.close();
        $("bar-fill").style.width = "100%";
        render({ id: ev.report_id, report: ev.report, markdown: ev.markdown });
        $("run").disabled = false;
        loadHistory();
      } else if (ev.type === "error") {
        es.close();
        $("log").appendChild(el("li", "Error: " + ev.message, "err"));
        $("run").disabled = false;
      }
    };
    es.onerror = () => {
      es.close();
      $("run").disabled = false;
    };
  } catch (e) {
    $("log").appendChild(el("li", "Error: " + e.message, "err"));
    $("run").disabled = false;
  }
}

async function loadHistory() {
  try {
    const d = await api("/ui/api/reports");
    const ul = $("history");
    ul.replaceChildren();
    for (const r of d.reports || []) {
      const li = el("li");
      const b = el("button", r.query, "link");
      b.type = "button";
      b.title = `${r.kind} · ${r.model || ""} · ${r.payer}`;
      b.addEventListener("click", async () => {
        const x = await api("/ui/api/reports/" + encodeURIComponent(r.id));
        render({ id: r.id, report: x.report, markdown: x.markdown });
      });
      li.appendChild(b);
      li.appendChild(el("span", " " + new Date(r.created_at * 1000).toLocaleString(), "muted"));
      ul.appendChild(li);
    }
  } catch (_) {}
}

document.addEventListener("DOMContentLoaded", () => {
  $("tab-research").addEventListener("click", () => setMode("research"));
  $("tab-compare").addEventListener("click", () => setMode("compare"));
  $("depth").addEventListener("change", estimate);
  $("items").addEventListener("change", estimate);
  $("form").addEventListener("submit", run);
  $("dl-md").addEventListener("click", () => current && download(`${current.id || "report"}.md`, "text/markdown", current.markdown));
  $("dl-json").addEventListener("click", () => current && download(`${current.id || "report"}.json`, "application/json", JSON.stringify(current.report, null, 2)));
  $("copy-md").addEventListener("click", () => current && navigator.clipboard.writeText(current.markdown));
  $("toggle-md").addEventListener("click", () => {
    const pre = $("r-md");
    pre.hidden = !pre.hidden;
    $("toggle-md").textContent = pre.hidden ? "Show Markdown" : "Hide Markdown";
  });
  loadModels();
  loadHistory();
  estimate();
});
