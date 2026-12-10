// Portal for the billing service. No frameworks, no third-party requests, no
// storage besides the HttpOnly session cookie set by the server.
"use strict";

const $ = (id) => document.getElementById(id);
const show = (id) => { for (const s of ["welcome", "created", "dashboard"]) $(s).hidden = s !== id; };
const usd = (micros) => (micros / 1e6).toLocaleString(undefined, { style: "currency", currency: "USD" });
let config = { payments: null, presets_cents: [], min_cents: 100, max_cents: 50000 };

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
}

async function init() {
  setup();
  try { config = await api("GET", "/api/v1/config"); } catch (_) { /* keep defaults */ }
  $("pay-off").hidden = !!config.payments;
  $("pay-on").hidden = !config.payments;
  const presets = $("presets");
  for (const c of config.presets_cents) {
    const b = el("button", usd(c * 1e4).replace(/\.00$/, ""));
    b.addEventListener("click", () => startTopup(c));
    presets.append(b);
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
