// Portal and Connect popup for the billing service. No frameworks, no third-party
// requests, textContent only. Storage: the HttpOnly session cookie, plus the
// pending Connect request in sessionStorage so it survives the sign-in redirect.
"use strict";

const $ = (id) => document.getElementById(id);
const SECTIONS = ["signin", "created", "approve", "already", "done", "keyhand", "unknown", "dashboard"];
const usd = (micros) => (micros / 1e6).toLocaleString(undefined, { style: "currency", currency: "USD" });
const LIMITS = [
  { id: "free", label: "Free only", micros: 0 },
  { id: "1", label: "$1", micros: 1000000 },
  { id: "5", label: "$5", micros: 5000000 },
  { id: "none", label: "No limit", micros: null },
];
const SIGNED_IN = { github: "Signed in with GitHub", google: "Signed in with Google", number: "Signed in with your account number", oauth: "Signed in" };

let config = { payments: null, presets_cents: [], min_cents: 100, max_cents: 50000, oauth: false, apps: [] };
let connectReq = null;   // {app, origin, services} from the site's popup URL
let connectInfo = null;  // the server's check of that request
let me = null;
let pickedLimit = "free";
let reconnecting = false;

function show(id) {
  for (const s of SECTIONS) $(s).hidden = s !== id;
  const connect = !!(connectInfo && connectInfo.valid);
  $("app-id").hidden = !connect || !["signin", "created", "approve", "already"].includes(id);
  $("signed-bar").hidden = !me || !["approve", "already", "dashboard"].includes(id);
  window.scrollTo(0, 0);
}

function el(tag, text, attrs) {
  const e = document.createElement(tag);
  if (text !== undefined) e.textContent = text;
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
  return e;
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

function limitText(micros) {
  if (micros === null || micros === undefined) return "No limit";
  if (micros === 0) return "Free models only";
  return usd(micros);
}

// ── the Connect request ───────────────────────────────────────────────────────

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

function clearConnect() {
  connectReq = null;
  connectInfo = null;
  try { sessionStorage.removeItem("billing_connect"); } catch (_) {}
  if (window.location.search) history.replaceState(null, "", "/");
}

function connectPath() {
  const p = new URLSearchParams();
  p.set("connect", connectReq.app);
  if (connectReq.origin) p.set("origin", connectReq.origin);
  if (connectReq.services && connectReq.services.length) p.set("services", connectReq.services.join(","));
  return "/?" + p.toString();
}

function closePopup() {
  clearConnect();
  if (window.opener) { window.close(); return; }
  start();
}

function renderAppIdentity() {
  const a = connectInfo.app;
  $("app-icon").setAttribute("src", a.icon);
  $("app-name").textContent = a.name;
  $("app-origin").textContent = "Verified site · " + connectInfo.target_origin.replace(/^https?:\/\//, "");
  $("signin-title").textContent = "Connect your wallet to " + a.name;
  $("signin-lead").textContent = "Free models work right away, with no payment.";
  document.title = "Connect " + a.name;
  for (const n of document.querySelectorAll(".connect-only")) n.hidden = false;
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

// ── screens ───────────────────────────────────────────────────────────────────

function showSignin() {
  const next = connectInfo && connectInfo.valid ? connectPath() : "/";
  for (const p of ["github", "google"]) {
    $("oauth-" + p).href = "/api/v1/login/oauth?provider=" + p + "&next=" + encodeURIComponent(next);
  }
  $("oauth-buttons").hidden = !config.oauth;
  show("signin");
}

function existingKey() {
  if (!me || !connectInfo || !connectInfo.valid) return null;
  return me.keys.filter((k) => k.label === connectInfo.app.id).pop() || null;
}

function showApprove() {
  const box = $("limits");
  box.replaceChildren();
  for (const l of LIMITS) {
    const b = el("button", l.label, { type: "button", role: "radio", "aria-checked": String(l.id === pickedLimit) });
    b.addEventListener("click", () => { pickedLimit = l.id; showApprove(); });
    box.append(b);
  }
  $("approve-balance").textContent = usd(me.balance_micros);
  $("add-credits").href = "/topup?app=" + encodeURIComponent(connectInfo.app.id);
  $("approve-fine").textContent = "The key goes only to " + connectInfo.target_origin.replace(/^https?:\/\//, "") +
    ". You can remove it from your wallet at any time.";
  show("approve");
}

function showAlready(key) {
  $("already-lead").textContent = "Your wallet gave this site a key on " + key.created_on +
    ". Reconnect if the site lost it, for example after you cleared its data or switched browsers.";
  $("already-site").textContent = connectInfo.target_origin.replace(/^https?:\/\//, "");
  $("already-limit").textContent = limitText(key.limit_micros);
  $("already-balance").textContent = usd(me.balance_micros);
  const match = LIMITS.find((l) => l.micros === (key.limit_micros === undefined ? null : key.limit_micros));
  pickedLimit = match ? match.id : "free";
  show("already");
}

function renderSignedBar() {
  $("signed-text").textContent = SIGNED_IN[me && me.signed_in_with] || "Signed in";
}

async function connectFlow() {
  if (!connectInfo || !connectInfo.valid) {
    renderEcosystem(connectInfo && connectInfo.apps ? connectInfo.apps : config.apps);
    return show("unknown");
  }
  renderAppIdentity();
  if (!me) return showSignin();
  renderSignedBar();
  const key = existingKey();
  if (key && !reconnecting) return showAlready(key);
  showApprove();
}

async function loadMe() {
  try { me = await api("GET", "/api/v1/me"); } catch (_) { me = null; }
  return me;
}

async function afterSignIn() {
  await loadMe();
  if (connectReq) return connectFlow();
  return loadDashboard();
}

// ── the plain portal ──────────────────────────────────────────────────────────

async function loadDashboard() {
  me = await api("GET", "/api/v1/me");
  renderSignedBar();
  $("balance").textContent = usd(me.balance_micros);

  const services = $("key-services");
  services.replaceChildren(el("legend", "Allowed services (none checked = all)"));
  for (const s of me.services.sort()) {
    const lab = el("label");
    const box = el("input", undefined, { type: "checkbox", value: s });
    lab.append(box, document.createTextNode(s));
    services.append(lab);
  }

  const names = Object.fromEntries((config.apps || []).map((a) => [a.id, a.name]));
  const keys = $("keys");
  keys.replaceChildren();
  for (const k of me.keys) {
    const li = el("li");
    const scope = k.services.length ? k.services.join(", ") : "all services";
    const limit = k.limit_micros === null || k.limit_micros === undefined ? "" :
      " · " + (k.limit_micros === 0 ? "free models only" : usd(k.spent_micros) + " of " + usd(k.limit_micros) + " spent");
    li.append(el("span", (names[k.label] || k.label || "key") + " · " + scope + limit + " · " + k.created_on));
    const del = el("button", names[k.label] ? "Disconnect" : "Delete", { class: "secondary", type: "button" });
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
      li.append(el("a", "waiting · open payment page", { href: t.checkout_url, rel: "noopener noreferrer" }));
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

// ── wiring ────────────────────────────────────────────────────────────────────

function setup() {
  $("create").addEventListener("click", async () => {
    try {
      const r = await api("POST", "/api/v1/accounts");
      $("new-number").textContent = r.account_number;
      $("saved").checked = false;
      $("continue").disabled = true;
      $("created-oauth-tip").hidden = !config.oauth;
      flash("");
      show("created");
    } catch (e) { flash(e.message, "err"); }
  });
  $("copy").addEventListener("click", () => navigator.clipboard && navigator.clipboard.writeText($("new-number").textContent));
  $("download").addEventListener("click", () => {
    const text = "Packetwraith wallet account number\n" + $("new-number").textContent +
      "\n\nSign in at https://pay.packetwraith.site. Nobody can recover this number for you.\n";
    const a = el("a", undefined, { href: URL.createObjectURL(new Blob([text], { type: "text/plain" })), download: "packetwraith-account-number.txt" });
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  });
  $("saved").addEventListener("change", (e) => { $("continue").disabled = !e.target.checked; });
  $("continue").addEventListener("click", () => afterSignIn().catch((e) => flash(e.message, "err")));
  $("back-signin").addEventListener("click", showSignin);

  $("login").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    try {
      await api("POST", "/api/v1/login", { account_number: $("number").value });
      $("number").value = "";
      flash("");
      await afterSignIn();
    } catch (e) { flash(e.status === 401 ? "We could not find that account number." : e.message, "err"); }
  });
  $("number").addEventListener("input", (e) => {
    const d = e.target.value.replace(/\D/g, "").slice(0, 16);
    e.target.value = d.replace(/(\d{4})(?=\d)/g, "$1 ");
  });

  $("switch").addEventListener("click", async () => {
    await api("POST", "/api/v1/logout").catch(() => {});
    me = null;
    $("key-once").hidden = true;
    if (connectReq) return connectFlow();
    showSignin();
  });
  for (const id of ["cancel-signin", "connect-cancel", "already-cancel", "unknown-close"]) {
    $(id).addEventListener("click", closePopup);
  }
  $("reconnect").addEventListener("click", () => { reconnecting = true; showApprove(); });

  $("connect-confirm").addEventListener("click", async () => {
    if (!connectInfo || !connectInfo.valid) return;
    const btn = $("connect-confirm");
    btn.disabled = true;
    try {
      const limit = LIMITS.find((l) => l.id === pickedLimit) || LIMITS[0];
      const body = {
        app: connectInfo.app.id,
        origin: connectInfo.target_origin,
        services: connectReq ? connectReq.services : [],
      };
      if (limit.micros !== null) body.limit_micros = limit.micros;
      const res = await api("POST", "/api/v1/connect", body);
      const a = connectInfo.app;
      const origin = res.target_origin;
      const payload = { type: "billing:connected", app: res.app, api_key: res.api_key, balance_micros: res.balance_micros };
      flash("");
      if (window.opener) {
        window.opener.postMessage(payload, origin);
        $("done-icon").setAttribute("src", a.icon);
        $("done-title").textContent = "Connected to " + a.name;
        $("done-site").textContent = origin.replace(/^https?:\/\//, "");
        $("done-limit").textContent = limitText(res.limit_micros);
        $("done-balance").textContent = usd(res.balance_micros);
        clearConnect();
        show("done");
        setTimeout(() => window.close(), 3000);
      } else {
        $("keyhand-lead").textContent = "We couldn't send you back automatically. Copy this one-time key and paste it into " +
          a.name + ". It's shown only once.";
        $("keyhand-key").textContent = res.api_key;
        clearConnect();
        show("keyhand");
      }
    } catch (e) { flash(e.message, "err"); }
    btn.disabled = false;
  });
  $("done-close").addEventListener("click", () => window.close());
  $("keyhand-copy").addEventListener("click", () => navigator.clipboard && navigator.clipboard.writeText($("keyhand-key").textContent));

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
    me = null;
    $("key-once").hidden = true;
    showSignin();
  });
  $("delete").addEventListener("click", async () => {
    if ($("confirm-delete").value !== "DELETE") return flash("Type DELETE to confirm.", "err");
    try {
      await api("DELETE", "/api/v1/me");
      me = null;
      flash("Your account is gone.", "ok");
      showSignin();
    } catch (e) { flash(e.message, "err"); }
  });
}

async function start() {
  if (connectReq) return connectFlow();
  if (!(await loadMe())) return showSignin();
  await loadDashboard();
  const m = /^#paid=(pay_[0-9a-f]+)$/.exec(window.location.hash);
  if (m) watchPayment(m[1]);
}

async function init() {
  setup();
  const qs = new URLSearchParams(window.location.search);
  const failed = qs.get("signin") === "failed";
  connectReq = loadConnectParams();
  try { config = await api("GET", "/api/v1/config"); } catch (_) { /* keep defaults */ }
  if (connectReq) {
    const p = new URLSearchParams();
    p.set("connect", connectReq.app);
    if (connectReq.origin) p.set("origin", connectReq.origin);
    if (connectReq.services && connectReq.services.length) p.set("services", connectReq.services.join(","));
    try { connectInfo = await api("GET", "/api/v1/connect?" + p.toString()); } catch (_) {}
  }
  if (failed) {
    $("signin-failed").hidden = false;
    history.replaceState(null, "", connectReq && connectInfo && connectInfo.valid ? connectPath() : "/");
  }
  $("pay-off").hidden = !!config.payments;
  $("pay-on").hidden = !config.payments;
  const presets = $("presets");
  for (const c of config.presets_cents) {
    const b = el("button", usd(c * 1e4).replace(/\.00$/, ""), { type: "button" });
    b.addEventListener("click", () => startTopup(c));
    presets.append(b);
  }
  await loadMe();
  try { await start(); } catch (_) { showSignin(); }
}

document.addEventListener("DOMContentLoaded", init);
