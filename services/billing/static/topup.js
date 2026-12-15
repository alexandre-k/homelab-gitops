// Branded per-app /topup page. No frameworks, strict CSP, textContent only,
// and open-redirect safe (redirects only to server-validated return prefixes).
"use strict";

const $ = (id) => document.getElementById(id);
const show = (id) => { for (const s of ["welcome", "created", "topup-view"]) $(s).hidden = s !== id; };
const usd = (micros) => (micros / 1e6).toLocaleString(undefined, { style: "currency", currency: "USD" });

let config = { payments: null, presets_cents: [], min_cents: 100, max_cents: 50000, oauth: false, apps: [] };
let ctx = { app: null, other_apps: [], return_url: null };
let selectedCents = 500;
let needMicros = 0;

function flash(msg, kind) {
  const f = $("flash");
  f.textContent = msg;
  f.className = "flash " + (kind || "");
  f.hidden = !msg;
}

window.addEventListener("error", (ev) => {
  flash("Error: " + (ev.message || "unexpected script error"), "err");
});
window.addEventListener("unhandledrejection", (ev) => {
  const msg = ev.reason && ev.reason.message ? ev.reason.message : String(ev.reason || "request failed");
  flash("Error: " + msg, "err");
});

function el(tag, text, attrs) {
  const e = document.createElement(tag);
  if (text !== undefined) e.textContent = text;
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
  return e;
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

function safeReturnTarget(url, paymentId) {
  if (!url || (!url.startsWith("https://") && !url.startsWith("http://"))) return null;
  const base = url.split("#")[0];
  return base + "#paid=" + encodeURIComponent(paymentId);
}

function selectPreset(cents) {
  selectedCents = cents;
  for (const btn of $("presets").querySelectorAll("button")) {
    const active = Number(btn.dataset.cents) === cents;
    btn.classList.toggle("selected", active);
    btn.setAttribute("aria-pressed", active ? "true" : "false");
  }
  $("pay-selected").textContent = "Pay " + usd(cents * 1e4).replace(/\.00$/, "");
}

function renderPresets() {
  const presets = $("presets");
  presets.replaceChildren();
  const sorted = [...config.presets_cents].sort((a, b) => a - b);
  if (!sorted.length) sorted.push(config.min_cents);

  let chosen = sorted[0];
  if (needMicros > 0) {
    const match = sorted.find((c) => c * 1e4 >= needMicros);
    if (match !== undefined) {
      chosen = match;
    } else {
      chosen = sorted[sorted.length - 1];
      const needCents = Math.min(config.max_cents, Math.max(config.min_cents, Math.ceil(needMicros / 1e4)));
      $("custom-amount").value = (needCents / 100).toFixed(2);
    }
    $("need-note").textContent = "Needed at least " + usd(needMicros) + " to continue.";
    $("need-note").hidden = false;
  }

  for (const c of sorted) {
    const b = el("button", usd(c * 1e4).replace(/\.00$/, ""), { type: "button", "data-cents": String(c), "aria-pressed": "false" });
    b.addEventListener("click", () => selectPreset(c));
    presets.append(b);
  }
  selectPreset(chosen);
}

function renderContext() {
  if (ctx.app) {
    $("topup-title").textContent = "Add credits for " + ctx.app.name;
    $("app-icon").setAttribute("src", ctx.app.icon);
    $("app-icon").hidden = false;
    if (ctx.other_apps && ctx.other_apps.length) {
      $("other-apps").textContent = "The same credits also work in " + ctx.other_apps.map((a) => a.name).join(", ") + ".";
    } else {
      $("other-apps").textContent = "Prepaid credits wallet.";
    }
  } else {
    $("topup-title").textContent = "Add credits";
    $("app-icon").hidden = true;
    const all = (ctx.other_apps && ctx.other_apps.length ? ctx.other_apps : config.apps) || [];
    $("other-apps").textContent = all.length ? ("Works in " + all.map((a) => a.name).join(", ") + ".") : "Prepaid credits wallet.";
  }

  if (ctx.return_url && (ctx.return_url.startsWith("https://") || ctx.return_url.startsWith("http://"))) {
    $("return-link").setAttribute("href", ctx.return_url);
    $("return-link").textContent = ctx.app ? ("Return to " + ctx.app.name) : "Return to app";
    $("return-link").hidden = false;
  } else {
    $("return-link").hidden = true;
  }
}

async function loadTopupView() {
  const me = await api("GET", "/api/v1/me");
  $("balance").textContent = usd(me.balance_micros);
  show("topup-view");
}

async function startTopup(cents) {
  try {
    flash("Opening the payment page…");
    const body = {
      amount_cents: cents,
      app: ctx.app ? ctx.app.id : null,
      return_url: ctx.return_url || null,
      from_topup_page: true,
    };
    const t = await api("POST", "/api/v1/topups", body);
    if (config.payments === "fake") {
      await api("POST", "/api/v1/topups/" + encodeURIComponent(t.id) + "/simulate");
      flash("Test payment received.", "ok");
      await loadTopupView();
      const target = safeReturnTarget(t.return_url || ctx.return_url, t.id);
      if (target) window.location.assign(target);
      return;
    }
    window.location.assign(t.checkout_url);
  } catch (e) { flash(e.message, "err"); }
}

async function watchPayment(id) {
  history.replaceState(null, "", window.location.pathname + window.location.search);
  for (let i = 0; i < 60; i++) {
    try {
      const p = await api("GET", "/api/v1/topups/" + encodeURIComponent(id));
      if (p.status === "settled") {
        flash("Payment received. Thank you!", "ok");
        await loadTopupView();
        const target = safeReturnTarget(ctx.return_url, id);
        if (target) {
          flash("Payment received. Returning to app…", "ok");
          window.location.assign(target);
        }
        return;
      }
      if (p.status === "expired") {
        flash("That payment expired. Nothing was charged.", "err");
        return;
      }
      flash("Waiting for payment to settle… (on-chain Bitcoin can take a few minutes)");
    } catch (e) {
      flash(e.message, "err");
      return;
    }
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
  $("continue").addEventListener("click", () => loadTopupView().catch((e) => flash(e.message, "err")));
  $("login").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    try {
      await api("POST", "/api/v1/login", { account_number: $("number").value });
      $("number").value = "";
      flash("");
      await loadTopupView();
    } catch (e) { flash(e.status === 401 ? "We could not find that account number." : e.message, "err"); }
  });
  $("number").addEventListener("input", (e) => {
    const d = e.target.value.replace(/\D/g, "").slice(0, 16);
    e.target.value = d.replace(/(\d{4})(?=\d)/g, "$1 ");
  });
  $("pay-selected").addEventListener("click", () => startTopup(selectedCents));
  $("custom").addEventListener("submit", (ev) => {
    ev.preventDefault();
    const cents = Math.round(parseFloat($("custom-amount").value.replace(",", ".")) * 100);
    if (!(cents >= config.min_cents && cents <= config.max_cents)) {
      return flash("Choose an amount between " + usd(config.min_cents * 1e4) + " and " + usd(config.max_cents * 1e4) + ".", "err");
    }
    startTopup(cents);
  });
}

async function init() {
  setup();
  const qs = new URLSearchParams(window.location.search);
  const rawNeed = Number(qs.get("need") || "0");
  needMicros = Number.isFinite(rawNeed) && rawNeed > 0 ? Math.floor(rawNeed) : 0;

  try { config = await api("GET", "/api/v1/config"); } catch (_) {}
  try {
    const q = new URLSearchParams();
    if (qs.get("app")) q.set("app", qs.get("app"));
    if (qs.get("return")) q.set("return", qs.get("return"));
    ctx = await api("GET", "/api/v1/topup-context?" + q.toString());
  } catch (_) {}

  renderContext();
  $("oauth-card").hidden = !config.oauth;
  if (config.oauth) {
    const next = window.location.pathname + window.location.search;
    $("oauth-login").href = "/api/v1/login/oauth?next=" + encodeURIComponent(next);
  }
  $("pay-off").hidden = !!config.payments;
  $("pay-on").hidden = !config.payments;
  renderPresets();

  try {
    await loadTopupView();
    const m = /^#paid=(pay_[0-9a-f]+)$/.exec(window.location.hash);
    if (m) watchPayment(m[1]);
  } catch (_) {
    show("welcome");
  }
}

document.addEventListener("DOMContentLoaded", init);
