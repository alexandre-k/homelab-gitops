// Portal for the billing service. No frameworks, no third-party requests, no
// storage besides the HttpOnly session cookie set by the server.
"use strict";

const $ = (id) => document.getElementById(id);
const show = (id) => { for (const s of ["welcome", "created", "dashboard"]) $(s).hidden = s !== id; };
const usd = (micros) => (micros / 1e6).toLocaleString(undefined, { style: "currency", currency: "USD" });
let config = { payments: null, presets_cents: [], min_cents: 100, max_cents: 50000, oauth: false, apps: [] };
let connectReq = null;
let connectInfo = null;

function loadConnectParams() {
  const qs = new URLSearchParams(window.location.search);
  const app = (qs.get("connect") || "").trim();
  const origin = (qs.get("origin") || "").trim().replace(/\/+$/, "");
  const services = (qs.get("services") || "").split(",").map((s) => s.trim()).filter(Boolean);
  if (app) {
    const req = { app, origin, services };
    try { sessionStorage.setItem("billing_connect", JSON.stringify(req)); } catch (_) {}
    return req;
  }
  try {
    const raw = sessionStorage.getItem("billing_connect");
    return raw ? JSON.parse(raw) : null;
  } catch (_) { return null; }
}

function clearConnectParams() {
  connectReq = null;
  connectInfo = null;
  try { sessionStorage.removeItem("billing_connect"); } catch (_) {}
  $("connect-card").hidden = true;
  $("ecosystem-card").hidden = true;
}

function renderEcosystem(apps) {
  const list = $("ecosystem-apps");
  list.replaceChildren();
  for (const a of apps || []) {
    const li = el("li", undefined, { class: "app-item" });
    const img = el("img", undefined, { src: a.icon, alt: "", width: "28", height: "28", class: "app-icon" });
    const meta = el("div");
    meta.append(el("strong", a.name), el("p", a.description, { class: "hint app-item-desc" }));
    li.append(img, meta);
    list.append(li);
  }
  $("ecosystem-card").hidden = !(apps && apps.length);
}

function renderConnectCard() {
  if (!connectReq) {
    $("connect-card").hidden = true;
    $("ecosystem-card").hidden = true;
    return;
  }
  if (!connectInfo || !connectInfo.valid) {
    $("connect-card").hidden = true;
    renderEcosystem(connectInfo && connectInfo.apps ? connectInfo.apps : config.apps);
    return;
  }
  $("ecosystem-card").hidden = true;
  $("connect-card").hidden = false;
  const a = connectInfo.app;
  const scopeText = connectInfo.scopes.length ? connectInfo.scopes.join(", ") : "all services";
  $("connect-icon").setAttribute("src", a.icon);
  $("connect-icon").hidden = false;
  $("connect-title").textContent = "Connect " + a.name;
  $("connect-app-desc").textContent = a.description;
  $("connect-desc").textContent = "Create a key scoped to " + scopeText + " and send it back to " + connectInfo.target_origin + ".";
  $("connect-confirm").textContent = "Connect & return to " + a.name;
}

function flash(msg, kind) {
  const f = $("flash");
  f.textContent = msg;
  f.className = "flash " + (kind || "");
  f.hidden = !msg;
}

async function api(method, path, body) {
  const opts = { method, headers: { "X-Requested-With": "billing" }, credentials: "same-origin" };
  if (body !== undefined) {
    opts.headers["Content-Type"] = "application/json";
    opts.body = JSON.stringify(body);
  }
  const r = await fetch(path, opts);
  const data = await r.json().catch(() => ({}));
  if (!r.ok) {
    const e = new Error(data.error || ("Something went wrong (" + r.status + ")"));
    e.status = r.status;
    throw e;
  }
  return data;
}

function el(tag, text, attrs) {
  const e = document.createElement(tag);
  if (text !== undefined) e.textContent = text;
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
  return e;
}

async function loadDashboard() {
  const me = await api("GET", "/api/v1/me");
  $("balance").textContent = usd(me.balance_micros);
  renderConnectCard();

  const services = $("key-services");
  services.replaceChildren(el("legend", "Allowed services (none checked = all)"));
  for (const s of me.services.sort()) {
    const lab = el("label");
    const box = el("input", undefined, { type: "checkbox", value: s });
    lab.append(box, document.createTextNode(s));
    services.append(lab);
  }

  const keys = $("keys");
  keys.replaceChildren();
  for (const k of me.keys) {
    const li = el("li");
    const scope = k.services.length ? k.services.join(", ") : "all services";
    li.append(el("span", (k.label || "key") + " · " + scope + " · " + k.created_on));
    const del = el("button", "Delete", { class: "secondary" });
    del.addEventListener("click", async () => {
      await api("DELETE", "/api/v1/keys/" + encodeURIComponent(k.id));
      loadDashboard();
    });
    li.append(del);
    keys.append(li);
  }
  if (!me.keys.length) keys.append(el("li", "No keys yet."));

  const topups = $("topups");
  topups.replaceChildren();
  for (const t of me.topups) {
    const li = el("li");
    li.append(el("span", new Date(t.created_at * 1000).toLocaleDateString() + " · " + usd(t.amount_micros)));
    if (t.status === "pending" && t.checkout_url) {
      const a = el("a", "waiting · open payment page", { href: t.checkout_url, rel: "noopener noreferrer" });
      li.append(a);
    } else {
      li.append(el("span", t.status === "settled" ? "received" : t.status));
    }
    topups.append(li);
  }
  if (!me.topups.length) topups.append(el("li", "No payments yet."));
  show("dashboard");
}

async function startTopup(cents) {
  try {
    flash("Opening the payment page…");
    const t = await api("POST", "/api/v1/topups", { amount_cents: cents });
    if (config.payments === "fake") {
      await api("POST", "/api/v1/topups/" + t.id + "/simulate");
      flash("Test payment received.", "ok");
      return loadDashboard();
    }
    window.location.assign(t.checkout_url);
  } catch (e) { flash(e.message, "err"); }
}

async function watchPayment(id) {
  history.replaceState(null, "", "/");
  for (let i = 0; i < 60; i++) {
    try {
      const p = await api("GET", "/api/v1/topups/" + encodeURIComponent(id));
      if (p.status === "settled") { flash("Payment received. Thank you!", "ok"); return loadDashboard(); }
      if (p.status === "expired") { flash("That payment expired. Nothing was charged.", "err"); return; }
      flash("Waiting for your payment to arrive… (on-chain Bitcoin can take a few minutes)");
    } catch (e) { flash(e.message, "err"); return; }
    await new Promise((r) => setTimeout(r, 5000));
  }
  flash("Still waiting. Your balance updates by itself once the payment arrives.");
}

function setup() {
  $("create").addEventListener("click", async () => {
    try {
      const r = await api("POST", "/api/v1/accounts");
      $("new-number").textContent = r.account_number;
      show("created");
      flash("");
    } catch (e) { flash(e.message, "err"); }
  });
  $("copy").addEventListener("click", () => navigator.clipboard && navigator.clipboard.writeText($("new-number").textContent));
  $("saved").addEventListener("change", (e) => { $("continue").disabled = !e.target.checked; });
  $("continue").addEventListener("click", () => loadDashboard().catch((e) => flash(e.message, "err")));
  $("login").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    try {
      await api("POST", "/api/v1/login", { account_number: $("number").value });
      $("number").value = "";
      flash("");
      await loadDashboard();
    } catch (e) { flash(e.status === 401 ? "We could not find that account number." : e.message, "err"); }
  });
  $("number").addEventListener("input", (e) => {
    const d = e.target.value.replace(/\D/g, "").slice(0, 16);
    e.target.value = d.replace(/(\d{4})(?=\d)/g, "$1 ");
  });
  $("custom").addEventListener("submit", (ev) => {
    ev.preventDefault();
    const cents = Math.round(parseFloat($("custom-amount").value.replace(",", ".")) * 100);
    if (!(cents >= config.min_cents && cents <= config.max_cents)) {
      return flash("Choose an amount between " + usd(config.min_cents * 1e4) + " and " + usd(config.max_cents * 1e4) + ".", "err");
    }
    startTopup(cents);
  });
  $("new-key").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const services = [...$("key-services").querySelectorAll("input:checked")].map((b) => b.value);
    try {
      const k = await api("POST", "/api/v1/keys", { label: $("key-label").value, services });
      $("key-once").textContent = "Copy this key now, it is shown only once: " + k.api_key;
      $("key-once").hidden = false;
      $("key-label").value = "";
      loadDashboard();
    } catch (e) { flash(e.message, "err"); }
  });
  $("logout").addEventListener("click", async () => {
    await api("POST", "/api/v1/logout");
    $("key-once").hidden = true;
    show("welcome");
  });
  $("delete").addEventListener("click", async () => {
    if ($("confirm-delete").value !== "DELETE") return flash("Type DELETE to confirm.", "err");
    try {
      await api("DELETE", "/api/v1/me");
      flash("Your account is gone.", "ok");
      show("welcome");
    } catch (e) { flash(e.message, "err"); }
  });
  $("connect-confirm").addEventListener("click", async () => {
    if (!connectInfo || !connectInfo.valid) return;
    try {
      const res = await api("POST", "/api/v1/connect", {
        app: connectInfo.app.id,
        origin: connectInfo.target_origin,
        services: connectReq ? connectReq.services : [],
      });
      const payload = { type: "billing:connected", app: res.app, api_key: res.api_key, balance_micros: res.balance_micros };
      clearConnectParams();
      if (window.opener) {
        window.opener.postMessage(payload, res.target_origin);
        window.close();
      } else {
        $("key-once").textContent = "Copy this key now, it is shown only once: " + res.api_key;
        $("key-once").hidden = false;
        loadDashboard();
      }
    } catch (e) { flash(e.message, "err"); }
  });
  $("connect-cancel").addEventListener("click", () => {
    clearConnectParams();
    if (window.location.search) history.replaceState(null, "", "/");
  });
}

async function init() {
  setup();
  connectReq = loadConnectParams();
  try { config = await api("GET", "/api/v1/config"); } catch (_) { /* keep defaults */ }
  if (connectReq) {
    const p = new URLSearchParams();
    p.set("connect", connectReq.app);
    if (connectReq.origin) p.set("origin", connectReq.origin);
    if (connectReq.services && connectReq.services.length) p.set("services", connectReq.services.join(","));
    try { connectInfo = await api("GET", "/api/v1/connect?" + p.toString()); } catch (_) {}
  }
  $("oauth-card").hidden = !config.oauth;
  if (config.oauth && connectInfo && connectInfo.valid) {
    const next = window.location.pathname + window.location.search;
    $("oauth-login").href = "/api/v1/login/oauth?next=" + encodeURIComponent(next);
  }
  $("pay-off").hidden = !!config.payments;
  $("pay-on").hidden = !config.payments;
  const presets = $("presets");
  for (const c of config.presets_cents) {
    const b = el("button", usd(c * 1e4).replace(/\.00$/, ""));
    b.addEventListener("click", () => startTopup(c));
    presets.append(b);
  }
  if (connectReq && (!connectInfo || !connectInfo.valid)) {
    renderEcosystem(connectInfo && connectInfo.apps ? connectInfo.apps : config.apps);
  }
  try {
    await loadDashboard();
    const m = /^#paid=(pay_[0-9a-f]+)$/.exec(window.location.hash);
    if (m) watchPayment(m[1]);
  } catch (_) {
    show("welcome");
  }
}

document.addEventListener("DOMContentLoaded", init);
