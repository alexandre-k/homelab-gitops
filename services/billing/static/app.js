// PacketWraith Account: balance, add credit, usage, connected apps and keys, payments,
// settings, the Connect screen sites open (?connect=<app>) and the branded /topup page.
// No frameworks, no third-party requests, no innerHTML with data: every node is built
// with the DOM API and text goes in through textContent. Storage: the HttpOnly session
// cookie; the account number in sessionStorage for this tab (so it can be shown and
// copied) and, only when the visitor ticks "Remember", in localStorage.
"use strict";

// ── small helpers ────────────────────────────────────────────────────────────

const ICONS = {
  menu: '<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="3" y1="6" x2="21" y2="6"/><line x1="3" y1="12" x2="21" y2="12"/><line x1="3" y1="18" x2="21" y2="18"/></svg>',
  home: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M3 9l9-7 9 7v11a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/><polyline points="9 22 9 12 15 12 15 22"/></svg>',
  services: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="2" y="3" width="20" height="8" rx="2"/><rect x="2" y="13" width="20" height="8" rx="2"/><line x1="6" y1="7" x2="6.01" y2="7"/><line x1="6" y1="17" x2="6.01" y2="17"/></svg>',
  credit: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="2" y="5" width="20" height="14" rx="2"/><line x1="2" y1="10" x2="22" y2="10"/></svg>',
  usage: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="18" y1="20" x2="18" y2="10"/><line x1="12" y1="20" x2="12" y2="4"/><line x1="6" y1="20" x2="6" y2="14"/></svg>',
  apps: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/></svg>',
  payments: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M4 2v20l3-2 3 2 3-2 3 2 4-2V2z"/><line x1="8" y1="8" x2="16" y2="8"/><line x1="8" y1="12" x2="16" y2="12"/><line x1="8" y1="16" x2="12" y2="16"/></svg>',
  settings: '<svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9c.26.6.85 1 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>',
  eye: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>',
  eyeOff: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94"/><path d="M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19"/><line x1="1" y1="1" x2="23" y2="23"/></svg>',
  copy: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>',
  plus: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/></svg>',
  search: '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="8"/><line x1="21" y1="21" x2="16.65" y2="16.65"/></svg>',
  back: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="19" y1="12" x2="5" y2="12"/><polyline points="12 19 5 12 12 5"/></svg>',
  check: '<svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><polyline points="20 6 9 17 4 12"/></svg>',
  external: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>',
  github: '<svg width="18" height="18" viewBox="0 0 24 24" fill="currentColor"><path d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0 1 12 6.844c.85.004 1.705.115 2.504.337 1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.019 10.019 0 0 0 22 12.017C22 6.484 17.522 2 12 2z"/></svg>',
  google: '<svg width="18" height="18" viewBox="0 0 24 24"><path fill="#4285F4" d="M23.745 12.27c0-.7-.06-1.4-.19-2.07H12v4.51h6.6c-.29 1.52-1.14 2.82-2.4 3.68v3.05h3.88c2.27-2.09 3.665-5.17 3.665-9.17z"/><path fill="#34A853" d="M12 24c3.24 0 5.95-1.08 7.93-2.91l-3.88-3.05c-1.08.72-2.45 1.16-4.05 1.16-3.12 0-5.77-2.11-6.72-4.96H1.29v3.14C3.26 21.3 7.31 24 12 24z"/><path fill="#FBBC05" d="M5.28 14.24c-.24-.72-.38-1.49-.38-2.24s.14-1.52.38-2.24V6.62H1.29C.47 8.24 0 10.06 0 12s.47 3.76 1.29 5.38l3.99-3.14z"/><path fill="#EA4335" d="M12 4.75c1.77 0 3.35.61 4.6 1.8l3.42-3.42C17.95 1.19 15.24 0 12 0 7.31 0 3.26 2.7 1.29 6.62l3.99 3.14c.95-2.85 3.6-4.96 6.72-4.96z"/></svg>',
  lock: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round"><rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/></svg>',
};

const SVG_PARSER = new DOMParser();
function icon(name) {
  const doc = SVG_PARSER.parseFromString(ICONS[name], "image/svg+xml");
  const node = document.importNode(doc.documentElement, true);
  node.setAttribute("aria-hidden", "true");
  return node;
}

/** h("div", {class: "x", on: {click: fn}}, child, "text", ...) */
function h(tag, attrs, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k === "on") for (const [ev, fn] of Object.entries(v)) e.addEventListener(ev, fn);
    else if (k === "text") e.textContent = v;
    else if (k === "value") e.value = v;
    else if (k === "checked") e.checked = !!v;
    else e.setAttribute(k, v === true ? "" : String(v));
  }
  for (const c of children.flat()) {
    if (c === null || c === undefined || c === false) continue;
    e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return e;
}

const SVGNS = "http://www.w3.org/2000/svg";
function s(tag, attrs, ...children) {
  const e = document.createElementNS(SVGNS, tag);
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, String(v));
  for (const c of children) e.append(c instanceof Node ? c : document.createTextNode(String(c)));
  return e;
}

const money = (micros) =>
  ((micros || 0) / 1e6).toLocaleString("en-US", { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 2 });
const moneyFine = (micros) => {
  const v = (micros || 0) / 1e6;
  if (v > 0 && v < 0.01) return "< $0.01";
  return money(micros);
};
const centsMoney = (cents) => money(cents * 1e4).replace(/\.00$/, "");
const fmtNumber = (d) => (d || "").replace(/\D/g, "").replace(/(\d{4})(?=\d)/g, "$1 ");
const maskNumber = (d) => (d ? "•••• •••• •••• " + d.replace(/\D/g, "").slice(-4) : "");
const host = (url) => (url || "").replace(/^https?:\/\//, "").replace(/\/.*$/, "");

function dayKey(d) {
  return d.getFullYear() + "-" + String(d.getMonth() + 1).padStart(2, "0") + "-" + String(d.getDate()).padStart(2, "0");
}
function fmtDay(key) {
  if (!key) return "—";
  const [y, m, d] = key.split("-").map(Number);
  const date = new Date(y, m - 1, d);
  const today = new Date();
  const yest = new Date(); yest.setDate(today.getDate() - 1);
  if (dayKey(date) === dayKey(today)) return "Today";
  if (dayKey(date) === dayKey(yest)) return "Yesterday";
  return date.toLocaleDateString("en-US", { month: "short", day: "numeric", year: y === today.getFullYear() ? undefined : "numeric" });
}
function fmtTime(sec) {
  const d = new Date(sec * 1000);
  const mins = Math.round((Date.now() - d.getTime()) / 60000);
  if (mins < 60) return "this hour";
  if (mins < 24 * 60) return Math.floor(mins / 60) + "h ago";
  return d.toLocaleDateString("en-US", { month: "short", day: "numeric" }) + ", " +
    d.toLocaleTimeString("en-US", { hour: "numeric" });
}

let toastTimer = null;
function toast(msg) {
  const t = document.getElementById("toast");
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { t.hidden = true; }, 2600);
}
function copyText(text, msg) {
  if (navigator.clipboard) navigator.clipboard.writeText(text).then(() => toast(msg || "Copied"), () => toast("Copy failed"));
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

// ── state ────────────────────────────────────────────────────────────────────

const SCOPE_NAMES = { news: "News membership", llm: "AI models" };
const scopeName = (id) => SCOPE_NAMES[id] || id;

const state = {
  config: { payments: null, presets_cents: [500, 1000, 2500], min_cents: 100, max_cents: 50000, apps: [], services_catalog: [], llm_api_url: "https://llm.packetwraith.site/v1" },
  me: null,
  usage: null,         // {rows, detail_days}
  number: null,        // digits of the signed-in account, when this browser knows them
  connect: null,       // {req, info} when a site opened us with ?connect=
  topup: null,         // {app, return_url, need, other_apps} on /topup
  watching: null,      // payment id being watched
};
const ui = {
  sidebar: false, reveal: false, flash: null, signinError: "", remember: false, oauthFailed: false,
  signup: null,        // {number, saved}
  amount: 500, custom: false, customValue: "",
  appsTab: "apps", appsSearch: "", drawer: false, newKey: null,
  newKeyModels: { status: "idle", list: [], error: "" }, newKeyModel: "",
  usageSvc: "all", usageKey: "all",
  deleting: false, deleteInput: "",
  connectLimit: "", connectDone: null, connectTimer: null, connectPaying: false,
};

const store = {
  get(k, area) { try { return (area || sessionStorage).getItem(k); } catch (_) { return null; } },
  set(k, v, area) { try { (area || sessionStorage).setItem(k, v); } catch (_) {} },
  del(k, area) { try { (area || sessionStorage).removeItem(k); } catch (_) {} },
};
function savedNumbers() {
  try { return JSON.parse(store.get("pw_saved", localStorage) || "[]").filter((n) => /^\d{16}$/.test(n)); } catch (_) { return []; }
}
function setSavedNumbers(list) { store.set("pw_saved", JSON.stringify(list.slice(0, 5)), localStorage); }
function rememberNumber(d) { setSavedNumbers([d].concat(savedNumbers().filter((n) => n !== d))); }
function forgetNumber(d) { setSavedNumbers(savedNumbers().filter((n) => n !== d)); }
function setCurrent(d) { state.number = d; if (d) store.set("pw_current", d); else store.del("pw_current"); }

const appById = (id) => (state.config.apps || []).find((a) => a.id === id) || null;
const isAppKey = (k) => !!k.app;
const keyExpired = (k) => !!k.expires_on && k.expires_on < dayKey(new Date());
function keyName(k) {
  const a = isAppKey(k) ? appById(k.app) : null;
  if (a && (!k.label || k.label === k.app)) return a.name;
  return k.label || (a ? a.name : "Unnamed key");
}
function keyDomain(k) {
  if (k.app_origin) return host(k.app_origin);
  const a = appById(k.app);
  return a ? a.domain : "";
}

// ── data ─────────────────────────────────────────────────────────────────────

async function loadMe() {
  try { state.me = await api("GET", "/api/v1/me"); } catch (_) { state.me = null; }
  return state.me;
}
async function loadUsage() {
  try { state.usage = await api("GET", "/api/v1/usage?days=30"); } catch (_) { state.usage = { rows: [], detail_days: 90 }; }
  return state.usage;
}

/** {daily: [30 values, oldest first], days: [keys], today, week, month} */
function spendSeries(filter) {
  const days = [];
  const index = {};
  for (let i = 29; i >= 0; i--) {
    const d = new Date(); d.setDate(d.getDate() - i);
    index[dayKey(d)] = days.length;
    days.push(dayKey(d));
  }
  const daily = new Array(30).fill(0);
  for (const r of (state.usage && state.usage.rows) || []) {
    if (filter && !filter(r)) continue;
    const i = index[dayKey(new Date(r.hour * 1000))];
    if (i !== undefined) daily[i] += r.micros;
  }
  const sum = (from) => daily.slice(from).reduce((a, b) => a + Math.max(0, b), 0);
  return { daily: daily.map((v) => Math.max(0, v)), days, today: sum(29), week: sum(23), month: sum(0) };
}

// ── charts ───────────────────────────────────────────────────────────────────

function spendChart(series) {
  const W = 600, H = 120, pad = 18;
  const max = Math.max(...series.daily, 0);
  const bw = W / series.daily.length;
  const svg = s("svg", { class: "chart", viewBox: "0 0 " + W + " " + H, role: "img", "aria-label": "Daily spending, last 30 days" });
  series.daily.forEach((v, i) => {
    const bh = max > 0 ? Math.max(v > 0 ? 2 : 0, (v / max) * (H - pad - 6)) : 0;
    const rect = s("rect", { class: "bar", x: (i * bw + 2).toFixed(1), y: (H - pad - bh).toFixed(1), width: (bw - 4).toFixed(1), height: bh.toFixed(1), rx: 2 });
    rect.append(s("title", {}, fmtDay(series.days[i]) + ": " + moneyFine(v)));
    svg.append(rect);
  });
  svg.append(s("line", { x1: 0, x2: W, y1: H - pad, y2: H - pad, stroke: "#2F2F3B" }));
  svg.append(s("text", { x: 0, y: H - 4 }, fmtDay(series.days[0])));
  svg.append(s("text", { x: W, y: H - 4, "text-anchor": "end" }, "Today"));
  svg.append(s("text", { x: W, y: 10, "text-anchor": "end" }, max > 0 ? "max " + moneyFine(max) + "/day" : "no spending yet"));
  return svg;
}

// ── layouts ──────────────────────────────────────────────────────────────────

const FOOT = "We store a scrambled form of your account number, your balance and, for 30 days, your payments. No names, emails, IP addresses or browsing data.";

function brand() {
  return h("div", { class: "row" }, h("div", { class: "brand-mark" }, "PW"), h("span", { class: "brand-name" }, "PacketWraith Account"));
}

function authLayout(...inner) {
  const c = state.connect && state.connect.info && state.connect.info.valid ? state.connect.info : null;
  const t = state.topup && state.topup.app ? state.topup : null;
  let banner = null;
  if (c && !state.me) {
    banner = h("div", { class: "banner" }, h("div", { class: "who" },
      h("img", { class: "app-icon", src: c.app.icon, alt: "" }),
      h("div", {}, h("strong", {}, c.app.name), " (" + host(c.target_origin) + ") wants to use your PacketWraith balance.")));
  } else if (t && !state.me) {
    banner = h("div", { class: "banner" }, h("div", { class: "who" },
      h("img", { class: "app-icon", src: t.app.icon, alt: "" }),
      h("div", {}, "Sign in to add credit for ", h("strong", {}, t.app.name), ".")));
  }
  return h("div", { class: "auth-shell" },
    h("header", { class: "auth-head" }, brand(), h("span", { class: "subtle small row" }, icon("lock"), location.host)),
    h("main", { class: "auth-center" }, flashNode(), banner, ...inner),
    h("footer", { class: "auth-foot" }, FOOT));
}

const NAV = [
  ["home", "Home", "home"], ["services", "Services", "services"], ["add-credit", "Add credit", "credit"],
  ["usage", "Usage", "usage"], ["apps", "Connected apps", "apps"], ["payments", "Payments", "payments"],
  ["settings", "Settings", "settings"],
];

function shell(active, title, body, back) {
  const nav = NAV.map(([route, label, ic]) => h("a", {
    href: "#/" + route, class: "nav-item" + (active === route ? " active" : ""),
    on: { click: () => { ui.sidebar = false; } },
  }, icon(ic), h("span", {}, label)));
  const d = state.number;
  const pill = h("div", { class: "acct-pill" },
    d ? h("span", { class: "muted" }, "Signed in with ", h("strong", { class: "mono" }, ui.reveal ? fmtNumber(d) : maskNumber(d)))
      : h("span", { class: "muted" }, signedInText()),
    d ? h("button", { type: "button", class: "icon-btn", on: { click: () => { ui.reveal = !ui.reveal; render(); } } },
      icon(ui.reveal ? "eyeOff" : "eye"), ui.reveal ? "Hide" : "Show") : null,
    d ? h("button", { type: "button", class: "icon-btn", on: { click: () => copyText(fmtNumber(d), "Account number copied") } }, icon("copy"), "Copy") : null,
    h("span", { class: "sep" }, "|"),
    h("button", { type: "button", class: "icon-btn", on: { click: switchAccount } }, "Switch account"),
    h("span", { class: "sep" }, "|"),
    h("button", { type: "button", class: "icon-btn", on: { click: signOut } }, "Sign out"));
  return h("div", { class: "app-shell" },
    h("div", { class: "sidebar-backdrop", hidden: !ui.sidebar, on: { click: () => { ui.sidebar = false; render(); } } }),
    h("aside", { class: "sidebar" + (ui.sidebar ? " open" : "") },
      h("div", {}, h("div", { class: "brand" }, h("div", { class: "brand-mark" }, "PW"), h("span", { class: "brand-name" }, "PacketWraith Account")),
        h("nav", { class: "nav-list", "aria-label": "Account" }, nav)),
      h("div", { class: "sidebar-foot" }, location.host)),
    h("div", { class: "main-col" },
      h("div", {},
        h("header", { class: "topbar" },
          h("div", { class: "topbar-left" },
            h("button", { type: "button", class: "menu-btn", "aria-label": "Menu", on: { click: () => { ui.sidebar = true; render(); } } }, icon("menu")),
            back ? h("a", { href: back, class: "menu-btn back-btn", "aria-label": "Back" }, icon("back")) : null,
            h("h1", { class: "page-title" }, title)),
          pill),
        h("main", { class: "content" }, flashNode(), body)),
      h("footer", { class: "footer" }, h("div", { class: "footer-inner" }, FOOT))));
}

function signedInText() {
  const m = state.me && state.me.signed_in_with;
  if (m === "github") return "Signed in with GitHub";
  if (m === "google") return "Signed in with Google";
  return "Signed in with your account number";
}

function flashNode() {
  if (!ui.flash) return null;
  return h("p", { class: "flash " + (ui.flash.kind || ""), role: ui.flash.kind === "err" ? "alert" : "status" }, ui.flash.msg);
}
function flash(msg, kind) { ui.flash = msg ? { msg, kind } : null; render(); }

function badge(kind, text) { return h("span", { class: "badge badge-" + kind }, text); }
function emptyCard(title, text, action) {
  return h("div", { class: "card" }, h("div", { class: "empty-state" }, h("strong", {}, title), h("p", {}, text), action || null));
}

// ── sign in / sign up ────────────────────────────────────────────────────────

/** Where the GitHub / Google sign-in comes back to: this same screen. */
function oauthNext() {
  if (state.connect || state.topup) return location.pathname + location.search;
  return "/#/home";
}
function oauthLinks() {
  const href = (p) => "/api/v1/login/oauth?provider=" + p + "&next=" + encodeURIComponent(oauthNext());
  return [
    h("a", { class: "btn btn-secondary btn-full", href: href("github") }, icon("github"), "Continue with GitHub"),
    h("a", { class: "btn btn-secondary btn-full", href: href("google") }, icon("google"), "Continue with Google"),
  ];
}
function oauthButtons() {
  if (!state.config.oauth) return null;
  return h("div", { class: "stack" }, oauthLinks(), h("p", { class: "divider small subtle" }, "or use your account number"));
}

function viewSignIn() {
  const saved = savedNumbers();
  const input = h("input", {
    id: "signin-number", class: "input mono", inputmode: "numeric", autocomplete: "off", spellcheck: "false",
    placeholder: "0000 0000 0000 0000", maxlength: "19", required: true,
    on: { input: (e) => { e.target.value = fmtNumber(e.target.value.replace(/\D/g, "").slice(0, 16)); } },
  });
  const chips = saved.length ? h("div", { class: "field" },
    h("span", { class: "label muted" }, "Saved on this device"),
    h("div", { class: "chip-row" }, saved.map((d) => h("div", { class: "acct-chip" },
      h("button", { type: "button", class: "chip-btn", on: { click: () => signIn(d, true) } }, maskNumber(d)),
      h("button", { type: "button", class: "acct-chip-x", title: "Forget this number on this device", "aria-label": "Forget", on: { click: () => { forgetNumber(d); render(); } } }, "×"))))) : null;
  const title = state.connect && state.connect.info && state.connect.info.valid
    ? "Sign in to continue to " + state.connect.info.app.name : "Sign in to your PacketWraith Account";
  return authLayout(
    h("div", { class: "card" },
      h("div", {}, h("h1", { class: "display auth-title" }, title),
        h("p", { class: "card-sub" }, state.config.oauth
          ? "Continue with GitHub or Google, or enter your 16-digit account number. No email or password is stored."
          : "Enter your 16-digit account number. There is no email or password.")),
      ui.oauthFailed ? h("p", { class: "flash err", role: "alert" }, "The GitHub or Google sign-in was canceled or timed out. Try again, or use your account number.") : null,
      oauthButtons(),
      chips,
      h("form", { class: "stack-lg", on: { submit: (e) => { e.preventDefault(); signIn(input.value.replace(/\D/g, ""), ui.remember); } } },
        h("div", { class: "field" }, h("label", { class: "label", for: "signin-number" }, "Account number"), input,
          ui.signinError ? h("p", { class: "error-text" }, ui.signinError) : null),
        h("label", { class: "checkline" },
          h("input", { type: "checkbox", checked: ui.remember, on: { change: (e) => { ui.remember = e.target.checked; } } }),
          h("span", {}, "Remember on this device")),
        h("button", { type: "submit", class: "btn btn-primary btn-full" }, "Sign in")),
      h("div", { class: "stack split-top small" },
        h("a", { href: "#/signup" }, "New here? Create an account"),
        h("span", { class: "subtle" }, state.config.oauth
          ? "GitHub and Google only link your sign-in to an anonymous account: we keep a scrambled ID, never your email or name."
          : "Only remember your number on a device you trust."))));
}

async function signIn(digits, remember) {
  if (!/^\d{16}$/.test(digits)) { ui.signinError = "An account number has 16 digits."; return render(); }
  try {
    await api("POST", "/api/v1/login", { account_number: digits });
    ui.signinError = "";
    ui.flash = null;
    setCurrent(digits);
    if (remember) rememberNumber(digits);
    await afterSignIn();
  } catch (e) {
    ui.signinError = e.status === 401 ? "We could not find that account number." : e.message;
    if (e.status === 401) forgetNumber(digits);
    render();
  }
}

function viewSignUp() {
  if (!ui.signup) {
    return authLayout(h("div", { class: "card" },
      h("div", {}, h("h1", { class: "display auth-title" }, "Create an account"),
        h("p", { class: "card-sub" }, "Your account is just a 16-digit number. There is no email or password, so if you lose the number nobody can recover your account or its balance.")),
      h("button", { type: "button", class: "btn btn-primary btn-full", on: { click: createAccount } }, "Create my account number"),
      state.config.oauth ? h("p", { class: "card-sub center" }, "Rather not keep a number? Continue with GitHub or Google instead: it makes the account for you.") : null,
      state.config.oauth ? h("div", { class: "stack" }, oauthLinks()) : null,
      h("div", { class: "center small" }, h("a", { href: "#/signin" }, "Already have an account? Sign in"))));
  }
  const n = fmtNumber(ui.signup.number);
  return authLayout(h("div", { class: "card" },
    h("div", {}, h("h1", { class: "display auth-title" }, "Save your account number"),
      h("p", { class: "card-sub" }, "Keep it somewhere safe, such as a password manager. You need it every time you sign in.")),
    h("div", { class: "key-display-lg" }, n),
    h("div", { class: "grid-2" },
      h("button", { type: "button", class: "btn btn-secondary", on: { click: () => copyText(n, "Account number copied") } }, icon("copy"), "Copy"),
      h("button", { type: "button", class: "btn btn-secondary", on: { click: () => downloadNumber(n) } }, "Download as .txt")),
    h("label", { class: "checkline" },
      h("input", { type: "checkbox", checked: ui.remember, on: { change: (e) => { ui.remember = e.target.checked; } } }),
      h("span", {}, "Remember on this device")),
    h("label", { class: "checkline" },
      h("input", { type: "checkbox", checked: ui.signup.saved, on: { change: (e) => { ui.signup.saved = e.target.checked; render(); } } }),
      h("span", {}, "I saved my account number somewhere safe")),
    h("button", { type: "button", class: "btn btn-primary btn-full", disabled: !ui.signup.saved, on: { click: finishSignUp } }, "Continue")));
}

async function createAccount() {
  try {
    const r = await api("POST", "/api/v1/accounts");
    ui.signup = { number: r.account_number.replace(/\D/g, ""), saved: false };
    ui.flash = null;
    render();
  } catch (e) { flash(e.message, "err"); }
}
function downloadNumber(n) {
  const text = "PacketWraith account number\n" + n + "\n\nSign in at https://" + location.host +
    ". Nobody can recover this number for you.\n";
  const a = h("a", { href: URL.createObjectURL(new Blob([text], { type: "text/plain" })), download: "packetwraith-account-number.txt" });
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}
async function finishSignUp() {
  setCurrent(ui.signup.number);
  if (ui.remember) rememberNumber(ui.signup.number);
  ui.signup = null;
  await afterSignIn();
}

async function afterSignIn() {
  await loadMe();
  if (!state.connect && !state.topup) {
    if (!location.hash || /^#\/(signin|signup)/.test(location.hash)) location.hash = "#/home";
    await loadUsage();
  }
  render();
}

async function signOut() {
  await api("POST", "/api/v1/logout").catch(() => {});
  state.me = null; state.usage = null; setCurrent(null);
  ui.reveal = false;
  if (!state.connect && !state.topup) location.hash = "#/signin";
  render();
}
async function switchAccount() {
  await signOut();
  ui.flash = { msg: "Signed out. Sign in with another account number." };
  render();
}

// ── home ─────────────────────────────────────────────────────────────────────

function serviceRows(full) {
  const list = state.config.services_catalog || [];
  if (!list.length) return [h("div", { class: "list-row muted" }, "No services are listed yet.")];
  return list.map((svc) => {
    const avail = svc.status === "available";
    return h("div", { class: "list-row" },
      h("div", {},
        h("div", { class: "row" }, h("strong", {}, svc.name), avail ? badge("success", "Available") : badge("neutral", "Coming soon")),
        svc.url ? h("div", { class: "muted small" }, host(svc.url)) : null,
        full && svc.description ? h("div", { class: "muted" }, svc.description) : null,
        full && svc.scopes && svc.scopes.length ? h("div", { class: "row small subtle" }, "Uses: " + svc.scopes.map(scopeName).join(", ")) : null),
      avail && svc.url
        ? h("a", { href: svc.url, class: "btn btn-secondary btn-sm", target: "_blank", rel: "noopener" }, "Open", icon("external"))
        : h("button", { type: "button", class: "btn btn-secondary btn-sm", disabled: true }, "Open"));
  });
}

function viewHome() {
  const me = state.me;
  const sp = spendSeries();
  const appKeys = me.keys.filter(isAppKey).slice().sort((a, b) => (a.created_on < b.created_on ? 1 : -1)).slice(0, 3);
  return shell("home", "Home", h("div", { class: "stack-lg" },
    me.balance_micros <= 0 ? h("div", { class: "banner" },
      h("div", {}, h("strong", {}, "Add credit to use paid services. "), h("span", { class: "muted" }, "Your balance is $0.00. Free AI models still work.")),
      h("a", { href: "#/add-credit", class: "btn btn-primary btn-sm" }, "Add credit")) : null,
    h("div", { class: "grid-12" },
      h("article", { class: "card col-5 spread" },
        h("div", {}, h("div", { class: "muted" }, "Available balance"), h("p", { class: "big-num" }, money(me.balance_micros)),
          h("p", { class: "card-sub" }, "Shared across all PacketWraith services and connected apps.")),
        h("div", {}, h("a", { href: "#/add-credit", class: "btn btn-primary" }, icon("plus"), "Add credit"))),
      h("article", { class: "card col-7" },
        h("div", { class: "card-header" },
          h("div", {}, h("h2", { class: "card-title" }, "Spending"), h("p", { class: "card-sub" }, "Last 30 days across your account")),
          h("a", { href: "#/usage", class: "small strong" }, "See details")),
        h("div", { class: "grid-3 split-y" },
          statMini("Today", sp.today), statMini("Last 7 days", sp.week), statMini("Last 30 days", sp.month)),
        spendChart(sp))),
    h("div", { class: "grid-12" },
      h("section", { class: "card col-7" },
        h("div", { class: "card-header" },
          h("div", {}, h("h2", { class: "card-title" }, "Your services"), h("p", { class: "card-sub" }, "What your balance pays for")),
          h("a", { href: "#/services", class: "small strong" }, "All services")),
        h("div", { class: "list-box" }, serviceRows(false))),
      h("section", { class: "card col-5" },
        h("div", { class: "card-header" },
          h("div", {}, h("h2", { class: "card-title" }, "Recently connected apps"), h("p", { class: "card-sub" }, "Sites you allowed to use your balance")),
          h("a", { href: "#/apps", class: "small strong" }, "Manage")),
        h("div", { class: "list-box" }, appKeys.length ? appKeys.map((k) => h("a", { href: "#/apps/" + encodeURIComponent(k.id), class: "list-row link-row" },
          h("div", { class: "who" }, appIcon(k), h("div", {}, h("div", { class: "strong" }, keyName(k)), h("div", { class: "muted small" }, keyDomain(k)))),
          h("span", { class: "subtle small" }, fmtDay(k.created_on))))
          : h("div", { class: "empty-state" }, h("p", {}, "No connected apps yet. When a site asks to use your balance and you allow it, it shows up here.")))))));
}
function statMini(label, micros) {
  return h("div", {}, h("div", { class: "muted small" }, label), h("div", { class: "mono strong" }, moneyFine(micros)));
}
function appIcon(k) {
  const a = appById(k.app);
  return a ? h("img", { class: "app-icon", src: a.icon, alt: "" }) : h("span", { class: "app-icon" });
}

function viewServices() {
  return shell("services", "Services", h("section", { class: "card" },
    h("div", {}, h("h2", { class: "card-title" }, "Your services"), h("p", { class: "card-sub" }, "Every service below uses your shared PacketWraith balance. Open one and it asks to connect the first time.")),
    h("div", { class: "list-box" }, serviceRows(true))));
}

// ── add credit (dashboard page and /topup) ──────────────────────────────────

function presets() {
  const p = (state.config.presets_cents || []).slice().sort((a, b) => a - b);
  return p.length ? p : [state.config.min_cents || 100];
}
function chosenCents() {
  if (!ui.custom) return ui.amount;
  const v = Math.round(parseFloat(String(ui.customValue).replace(",", ".")) * 100);
  return Number.isFinite(v) ? v : 0;
}
function amountPicker(onPay, payLabel) {
  const grid = h("div", { class: "amt-grid" },
    presets().map((c) => h("button", {
      type: "button", class: "amt-btn" + (!ui.custom && ui.amount === c ? " active" : ""), "aria-pressed": String(!ui.custom && ui.amount === c),
      on: { click: () => { ui.custom = false; ui.amount = c; render(); } },
    }, centsMoney(c))),
    h("button", { type: "button", class: "amt-btn" + (ui.custom ? " active" : ""), "aria-pressed": String(ui.custom),
      on: { click: () => { ui.custom = true; render(); } } }, "Custom"));
  const custom = ui.custom ? h("div", { class: "field" },
    h("label", { class: "label", for: "custom-credit" }, "Custom amount (" + centsMoney(state.config.min_cents) + " to " + centsMoney(state.config.max_cents) + ")"),
    h("div", { class: "input-wrap" }, h("span", { class: "input-prefix" }, "$"),
      h("input", { id: "custom-credit", class: "input mono has-prefix", inputmode: "decimal", value: ui.customValue,
        on: { input: (e) => { ui.customValue = e.target.value; const b = document.getElementById("pay-btn"); if (b) b.textContent = payText(payLabel); } } }))) : null;
  if (!state.config.payments) return [h("p", { class: "card-sub" }, "Payments are not switched on yet.")];
  return [
    h("div", { class: "field" }, h("span", { class: "label" }, "Choose an amount"), grid), custom,
    h("p", { class: "card-sub" }, "You pay on a secure BTCPay page with Bitcoin, Lightning or a stablecoin from any wallet app (scan the QR code). Your balance updates as soon as the payment arrives."),
    h("button", { id: "pay-btn", type: "button", class: "btn btn-primary btn-full", on: { click: onPay } }, payText(payLabel)),
  ];
}
function payText(label) {
  const c = chosenCents();
  return (label || "Pay") + (c > 0 ? " " + money(c * 1e4) : "");
}

async function startTopup(opts) {
  const cents = chosenCents();
  const cfg = state.config;
  if (!(cents >= cfg.min_cents && cents <= cfg.max_cents)) {
    return flash("Choose an amount between " + centsMoney(cfg.min_cents) + " and " + centsMoney(cfg.max_cents) + ".", "err");
  }
  try {
    flash("Opening the payment page…");
    const t = await api("POST", "/api/v1/topups", Object.assign({ amount_cents: cents }, opts || {}));
    if (cfg.payments === "fake") {
      await api("POST", "/api/v1/topups/" + encodeURIComponent(t.id) + "/simulate");
      await loadMe();
      flash("Test payment received.", "ok");
      return t;
    }
    if (opts && opts.newTab) {
      window.open(t.checkout_url, "_blank", "noopener");
      return t;
    }
    window.location.assign(t.checkout_url);
    return t;
  } catch (e) { flash(e.message, "err"); return null; }
}

function viewAddCredit() {
  const me = state.me;
  return shell("add-credit", "Add credit", h("div", { class: "grid-12" },
    h("section", { class: "card col-7" },
      h("div", { class: "row-between" }, h("span", { class: "muted" }, "Current balance"), h("span", { class: "mono value-lg" }, money(me.balance_micros))),
      amountPicker(() => startTopup({})))));
}

function viewTopup() {
  const t = state.topup;
  const me = state.me;
  const head = t.app
    ? h("div", { class: "who" }, h("img", { class: "app-icon-lg", src: t.app.icon, alt: "" }),
      h("div", {}, h("div", { class: "small", text: t.app.domain || "" }), h("h1", { class: "display connect-title" }, "Add credit for " + t.app.name)))
    : h("h1", { class: "display connect-title" }, "Add credit");
  const others = (t.other_apps || []).map((a) => a.name);
  return authLayout(h("div", { class: "card" },
    head,
    others.length ? h("p", { class: "card-sub" }, "The same balance also works in " + others.join(", ") + ".") : null,
    h("div", { class: "row-between split-top" }, h("span", { class: "muted" }, "Current balance"),
      h("span", { class: "mono value-lg" + (me.balance_micros < 1e6 ? " warn-text" : "") }, money(me.balance_micros))),
    t.need ? h("p", { class: "card-sub" }, "You need at least " + money(t.need) + " to continue.") : null,
    amountPicker(() => startTopup({ app: t.app ? t.app.id : null, return_url: t.return_url, from_topup_page: true })),
    t.return_url ? h("a", { href: t.return_url, class: "btn btn-ghost btn-full" }, "Return to " + (t.app ? t.app.name : "the app")) : null,
    h("a", { href: "/#/home", class: "btn btn-ghost btn-sm" }, "Open my account")));
}

// ── usage ────────────────────────────────────────────────────────────────────

function viewUsage() {
  const me = state.me;
  const keys = Object.fromEntries(me.keys.map((k) => [k.id, k]));
  const rows = ((state.usage && state.usage.rows) || []).filter((r) =>
    (ui.usageSvc === "all" || r.service === ui.usageSvc) &&
    (ui.usageKey === "all" || (ui.usageKey === "account" ? !r.key_id : r.key_id === ui.usageKey)));
  const filter = (r) => rows.includes(r);
  const sp = spendSeries(filter);
  const services = Array.from(new Set(((state.usage && state.usage.rows) || []).map((r) => r.service).concat(me.services || []))).sort();
  const who = (r) => (r.key_id ? (keys[r.key_id] ? keyName(keys[r.key_id]) : "Deleted key") : "Account number");
  const table = rows.length ? h("div", { class: "table-wrap" }, h("table", {},
    h("thead", {}, h("tr", {}, h("th", {}, "Time"), h("th", {}, "Service"), h("th", {}, "App or key"), h("th", { class: "right" }, "Amount"))),
    h("tbody", {}, rows.slice().reverse().slice(0, 300).map((r) => h("tr", {},
      h("td", { class: "muted" }, fmtTime(r.hour)),
      h("td", {}, badge("neutral", scopeName(r.service))),
      h("td", {}, who(r)),
      h("td", { class: "mono right" }, r.micros < 0 ? "−" + moneyFine(-r.micros) : moneyFine(r.micros)))))))
    : emptyCard("No spending yet", "Charges show up here once you use a connected service.");
  const sel = (value, opts, onchange, label) => h("select", { class: "select inline-select", "aria-label": label, on: { change: (e) => { onchange(e.target.value); render(); } } },
    opts.map(([v, t]) => h("option", { value: v, selected: v === value ? true : null }, t)));
  return shell("usage", "Usage", h("div", { class: "stack-lg" },
    h("div", { class: "row" },
      sel(ui.usageSvc, [["all", "All services"]].concat(services.map((sv) => [sv, scopeName(sv)])), (v) => { ui.usageSvc = v; }, "Service"),
      sel(ui.usageKey, [["all", "All apps and keys"], ["account", "Account number"]].concat(me.keys.map((k) => [k.id, keyName(k)])), (v) => { ui.usageKey = v; }, "App or key")),
    h("div", { class: "grid-4" }, statCard("Today", sp.today), statCard("Last 7 days", sp.week), statCard("Last 30 days", sp.month),
      statCard("Balance", me.balance_micros)),
    h("article", { class: "card" }, h("div", {}, h("h2", { class: "card-title" }, "Spending over time"),
      h("p", { class: "card-sub" }, "Last 30 days. Times are rounded to the hour, and detail is kept for " + ((state.usage && state.usage.detail_days) || 90) + " days.")), spendChart(sp)),
    table));
}
function statCard(label, micros) {
  return h("div", { class: "card" }, h("span", { class: "muted small" }, label), h("span", { class: "mono value-xl" }, moneyFine(micros)));
}

// ── connected apps and keys ─────────────────────────────────────────────────

function sourceCell(k) {
  if (isAppKey(k)) {
    return h("div", { class: "source" }, badge("accent", "OAuth"),
      h("span", { class: "muted" }, (appById(k.app) || { name: k.app }).name + " · " + keyDomain(k)));
  }
  return badge("neutral", "Made by you");
}
function limitCell(k) {
  if (k.limit_micros === null || k.limit_micros === undefined) return h("span", { class: "muted" }, "No limit");
  if (k.limit_micros === 0) return h("span", { class: "muted" }, "Free models only");
  const fill = h("div", { class: "progress-fill" });
  fill.style.width = Math.min(100, Math.round((k.spent_micros / k.limit_micros) * 100)) + "%";
  return h("div", {}, h("div", { class: "mono" }, moneyFine(k.spent_micros) + " of " + money(k.limit_micros)), h("div", { class: "progress-track" }, fill));
}
function statusBadge(k) { return keyExpired(k) ? badge("warning", "Expired") : badge("success", "Active"); }
function scopesCell(k) {
  return k.services && k.services.length ? h("div", { class: "row" }, k.services.map((sv) => badge("neutral", scopeName(sv)))) : h("span", { class: "muted" }, "All services");
}

async function removeKey(k) {
  const what = isAppKey(k) ? "Remove " + keyName(k) + "'s access? The site will ask to connect again next time." : "Delete the key \u201c" + keyName(k) + "\u201d? Programs using it stop working.";
  if (!window.confirm(what)) return false;
  try {
    await api("DELETE", "/api/v1/keys/" + encodeURIComponent(k.id));
    await loadMe();
    toast(isAppKey(k) ? "Access removed" : "Key deleted");
    return true;
  } catch (e) { flash(e.message, "err"); return false; }
}

function viewApps() {
  const me = state.me;
  const q = ui.appsSearch.trim().toLowerCase();
  const wantApp = ui.appsTab === "apps";
  const keys = me.keys.filter((k) => isAppKey(k) === wantApp &&
    (!q || keyName(k).toLowerCase().includes(q) || keyDomain(k).toLowerCase().includes(q)));
  const counts = { apps: me.keys.filter(isAppKey).length, advanced: me.keys.filter((k) => !isAppKey(k)).length };
  const table = keys.length ? h("div", { class: "table-wrap" }, h("table", {},
    h("thead", {}, h("tr", {}, ["Name", wantApp ? "Where it came from" : "How it was made", "Can use", "Last used", "Spent", "Spending limit", "Status", ""].map((t) => h("th", {}, t)))),
    h("tbody", {}, keys.map((k) => h("tr", {
      class: "clickable" + (keyExpired(k) ? " dimmed" : ""), tabindex: "0",
      on: { click: () => { location.hash = "#/apps/" + encodeURIComponent(k.id); }, keydown: (e) => { if (e.key === "Enter") location.hash = "#/apps/" + encodeURIComponent(k.id); } },
    },
      h("td", {}, h("div", { class: "who" }, wantApp ? appIcon(k) : null, h("span", { class: "app-name strong" }, keyName(k)))),
      h("td", {}, sourceCell(k)),
      h("td", {}, scopesCell(k)),
      h("td", { class: "muted" }, k.last_used_on ? fmtDay(k.last_used_on) : "Never"),
      h("td", { class: "mono" }, moneyFine(k.spent_micros)),
      h("td", {}, limitCell(k)),
      h("td", {}, statusBadge(k)),
      h("td", { class: "actions" }, h("button", { type: "button", class: "btn btn-secondary btn-sm",
        on: { click: (e) => { e.stopPropagation(); removeKey(k).then((ok) => ok && render()); } } }, wantApp ? "Remove" : "Delete")))))))
    : emptyCard("Nothing here yet", wantApp
      ? "No connected apps yet. When you allow a site to use your balance, it appears here with its name and address."
      : "No keys made by you yet. Use \u201cCreate key\u201d for a desktop program or a script.");
  return shell("apps", "Connected apps", h("div", { class: "stack-lg" },
    h("div", { class: "row-between" },
      h("div", { class: "row" },
        h("div", { class: "seg", role: "tablist" },
          h("button", { type: "button", role: "tab", "aria-selected": String(wantApp), class: "seg-btn" + (wantApp ? " active" : ""), on: { click: () => { ui.appsTab = "apps"; render(); } } }, "Apps (" + counts.apps + ")"),
          h("button", { type: "button", role: "tab", "aria-selected": String(!wantApp), class: "seg-btn" + (!wantApp ? " active" : ""), on: { click: () => { ui.appsTab = "advanced"; render(); } } }, "Advanced (" + counts.advanced + ")")),
        h("div", { class: "input-wrap search" }, h("span", { class: "input-icon" }, icon("search")),
          h("input", { class: "input has-icon", type: "search", placeholder: "Search…", "aria-label": "Search", value: ui.appsSearch,
            on: { input: (e) => { ui.appsSearch = e.target.value; render(); const i = document.querySelector(".search input"); if (i) { i.focus(); i.setSelectionRange(i.value.length, i.value.length); } } } }))),
      !wantApp ? h("button", { type: "button", class: "btn btn-primary", on: { click: () => { ui.drawer = true; ui.newKey = null; render(); } } }, icon("plus"), "Create key") : null),
    h("p", { class: "card-sub" }, wantApp
      ? "Sites that got a key when you clicked Allow on their Connect screen. Each shows the site it was given to."
      : "Keys you made yourself, for programs such as an AI client. Copy a key when you create it: it is shown only once."),
    table,
    ui.drawer ? newKeyDrawer() : null));
}

function llmBaseUrl() {
  return String((state.config && state.config.llm_api_url) || "https://llm.packetwraith.site/v1").replace(/\/+$/, "");
}

function byokCurlSnippet(apiKey, model) {
  const base = llmBaseUrl();
  const m = (model || "").trim() || "<model-id>";
  return `curl ${base}/chat/completions \\\n  -H "Authorization: Bearer ${apiKey}" \\\n  -H "Content-Type: application/json" \\\n  -d '{"model":"${m}","messages":[{"role":"user","content":"hi"}]}'`;
}

async function loadNewKeyModels(apiKey) {
  ui.newKeyModels = { status: "loading", list: [], error: "" };
  try {
    const res = await fetch(llmBaseUrl() + "/models", {
      headers: { Authorization: "Bearer " + apiKey },
    });
    if (!res.ok) throw new Error("HTTP " + res.status);
    const data = await res.json();
    const list = Array.isArray(data && data.data)
      ? Array.from(new Set(data.data.map((m) => m && m.id).filter(Boolean))).sort()
      : [];
    if (!ui.newKey || ui.newKey.api_key !== apiKey) return;
    ui.newKeyModels = { status: "ok", list, error: "" };
    if (!ui.newKeyModel && list.length) {
      ui.newKeyModel = list.find((id) => id === "fast") || list.find((id) => id.startsWith("llama-swap/")) || list[0];
    }
    render();
  } catch (e) {
    if (!ui.newKey || ui.newKey.api_key !== apiKey) return;
    ui.newKeyModels = { status: "err", list: [], error: String((e && e.message) || e) };
    render();
  }
}

function newKeyDrawer() {
  const close = () => {
    ui.drawer = false;
    ui.newKey = null;
    ui.newKeyModels = { status: "idle", list: [], error: "" };
    ui.newKeyModel = "";
    render();
  };
  let body;
  if (ui.newKey) {
    const base = llmBaseUrl();
    const ms = ui.newKeyModels;
    const modelHint = ms.status === "loading"
      ? "Loading available models…"
      : ms.status === "ok"
        ? (ms.list.length ? ms.list.length + " models available. Start typing to autocomplete." : "No models returned by the endpoint.")
        : ms.status === "err"
          ? "Could not load models list (" + ms.error + "). You can still type a model ID manually."
          : "";
    body = h("div", { class: "stack-lg" },
      h("span", { class: "badge badge-warning" }, "Copy it now. You won't see it again."),
      h("div", { class: "field" }, h("span", { class: "label" }, "Your new key"), h("div", { class: "key-display-lg small-key" }, ui.newKey.api_key)),
      h("button", { type: "button", class: "btn btn-secondary btn-full", on: { click: () => copyText(ui.newKey.api_key, "Key copied") } }, icon("copy"), "Copy key"),
      h("div", { class: "byok-box" },
        h("div", { class: "stack" },
          h("span", { class: "strong" }, "Use in any OpenAI-compatible app (BYOK)"),
          h("p", { class: "small muted" }, "Paste the base URL below and your new key as the API key (Bearer token).")),
        h("div", { class: "field" },
          h("label", { class: "label", for: "nk-base-url" }, "OpenAI-compatible base URL"),
          h("div", { class: "input-copy-row" },
            h("input", { id: "nk-base-url", class: "input mono", readonly: true, value: base }),
            h("button", { type: "button", class: "btn btn-secondary btn-sm", on: { click: () => copyText(base, "Base URL copied") } }, icon("copy"), "Copy"))),
        h("div", { class: "field" },
          h("label", { class: "label", for: "nk-model" }, "Model"),
          h("div", { class: "input-copy-row" },
            h("input", {
              id: "nk-model", class: "input mono", list: "nk-models-list", autocomplete: "off",
              placeholder: "Type or pick a model…", value: ui.newKeyModel,
              on: {
                input: (e) => {
                  ui.newKeyModel = e.target.value;
                  const pre = document.getElementById("nk-curl-preview");
                  if (pre) pre.textContent = byokCurlSnippet(ui.newKey.api_key, ui.newKeyModel);
                },
              },
            }),
            h("button", { type: "button", class: "btn btn-secondary btn-sm", on: { click: () => copyText(ui.newKeyModel || "", "Model copied") } }, icon("copy"), "Copy")),
          h("datalist", { id: "nk-models-list" }, ms.list.map((id) => h("option", { value: id }))),
          modelHint ? h("span", { class: "small muted" }, modelHint) : null),
        h("div", { class: "field" },
          h("div", { class: "row-between" },
            h("span", { class: "label" }, "Quick test (curl)"),
            h("button", { type: "button", class: "icon-btn", on: { click: () => copyText(byokCurlSnippet(ui.newKey.api_key, ui.newKeyModel), "curl copied") } }, icon("copy"), "Copy")),
          h("pre", { id: "nk-curl-preview", class: "code-block" }, byokCurlSnippet(ui.newKey.api_key, ui.newKeyModel)))),
      h("button", { type: "button", class: "btn btn-primary btn-full", on: { click: close } }, "Done"));
  } else {
    const services = (state.me.services || []).slice().sort();
    body = h("form", { class: "stack-lg", on: { submit: createManualKey } },
      h("div", { class: "field" }, h("label", { class: "label", for: "nk-name" }, "Name"),
        h("input", { id: "nk-name", class: "input", required: true, maxlength: "40", placeholder: "e.g. Desktop AI app" })),
      services.length ? h("fieldset", { class: "field plain" }, h("legend", { class: "label" }, "Which services it can use (none checked = all)"),
        services.map((sv) => h("label", { class: "checkline" }, h("input", { type: "checkbox", name: "nk-svc", value: sv }), h("span", {}, scopeName(sv))))) : null,
      h("div", { class: "field" }, h("label", { class: "label", for: "nk-limit" }, "Spending limit (optional, 0 = free models only)"),
        h("div", { class: "input-wrap" }, h("span", { class: "input-prefix" }, "$"),
          h("input", { id: "nk-limit", class: "input mono has-prefix", inputmode: "decimal", placeholder: "No limit" }))),
      h("div", { class: "field" }, h("label", { class: "label", for: "nk-exp" }, "Last day it works (optional)"),
        h("input", { id: "nk-exp", class: "input", type: "date", min: dayKey(new Date()) })),
      h("button", { type: "submit", class: "btn btn-primary btn-full" }, "Create key"));
  }
  return h("div", { class: "drawer-backdrop", on: { click: (e) => { if (e.target === e.currentTarget) close(); } } },
    h("div", { class: "drawer", role: "dialog", "aria-modal": "true", "aria-label": "Create key" },
      h("div", { class: "stack-lg" },
        h("div", { class: "card-header" }, h("h2", { class: "display value-lg" }, "Create key"),
          h("button", { type: "button", class: "icon-btn", "aria-label": "Close", on: { click: close } }, "✕")),
        body)));
}

function parseLimit(raw) {
  const t = String(raw || "").trim();
  if (!t) return { ok: true, value: null };
  const v = Math.round(parseFloat(t.replace(",", ".")) * 1e6);
  if (!Number.isFinite(v) || v < 0) return { ok: false };
  return { ok: true, value: v };
}

async function createManualKey(ev) {
  ev.preventDefault();
  const f = ev.target;
  const limit = parseLimit(f.querySelector("#nk-limit").value);
  if (!limit.ok) return flash("The spending limit must be an amount in dollars.", "err");
  const body = {
    label: f.querySelector("#nk-name").value,
    services: Array.from(f.querySelectorAll('input[name="nk-svc"]:checked')).map((c) => c.value),
  };
  if (limit.value !== null) body.limit_micros = limit.value;
  const exp = f.querySelector("#nk-exp").value;
  if (exp) body.expires_on = exp;
  try {
    ui.newKey = await api("POST", "/api/v1/keys", body);
    ui.newKeyModel = "";
    ui.newKeyModels = { status: "loading", list: [], error: "" };
    ui.flash = null;
    await loadMe();
    render();
    loadNewKeyModels(ui.newKey.api_key);
  } catch (e) { flash(e.message, "err"); }
}

function viewKeyDetail(id) {
  const me = state.me;
  const k = me.keys.find((x) => x.id === id);
  if (!k) {
    return shell("apps", "Not found", h("div", { class: "card" }, h("p", {}, "This app or key could not be found. It may have been removed."),
      h("a", { href: "#/apps", class: "btn btn-secondary" }, "Back to Connected apps")), "#/apps");
  }
  const sp = spendSeries((r) => r.key_id === k.id);
  const bySvc = {};
  for (const r of (state.usage && state.usage.rows) || []) if (r.key_id === k.id) bySvc[r.service] = (bySvc[r.service] || 0) + r.micros;
  const svcRows = Object.keys(bySvc).length
    ? Object.entries(bySvc).map(([sv, m]) => h("div", { class: "list-row" }, h("span", {}, scopeName(sv)), h("span", { class: "mono" }, moneyFine(m))))
    : [h("div", { class: "list-row muted" }, "No spending in the last 30 days.")];
  const a = appById(k.app);
  const howAdded = isAppKey(k)
    ? h("div", { class: "input static-input source" }, badge("accent", "OAuth"), "Connected from " + keyDomain(k))
    : h("div", { class: "input static-input" }, "Made by you");
  const limitVal = k.limit_micros === null || k.limit_micros === undefined ? "" : String(k.limit_micros / 1e6);
  const form = h("form", { class: "card", on: { submit: (e) => saveKey(e, k) } },
    h("h2", { class: "card-title" }, "Details and limits"),
    h("div", { class: "grid-12" },
      h("div", { class: "field col-7" }, h("label", { class: "label", for: "ad-name" }, "Name"),
        h("input", { id: "ad-name", class: "input", maxlength: "40", value: keyName(k) })),
      h("div", { class: "field col-5" }, h("span", { class: "label" }, "How it was added"), howAdded),
      h("div", { class: "field col-4" }, h("span", { class: "label" }, "Date added"), h("div", { class: "input static-input" }, fmtDay(k.created_on))),
      h("div", { class: "field col-4" }, h("label", { class: "label", for: "ad-exp" }, "Last day it works"),
        h("input", { id: "ad-exp", class: "input", type: "date", value: k.expires_on || "" })),
      h("div", { class: "field col-4" }, h("label", { class: "label", for: "ad-limit" }, "Spending limit ($)"),
        h("input", { id: "ad-limit", class: "input mono", inputmode: "decimal", placeholder: "No limit", value: limitVal }))),
    h("p", { class: "card-sub" }, "Leave the limit empty for no limit, or put 0 to allow free models only. Spent so far: " + moneyFine(k.spent_micros) + "."),
    h("div", { class: "row-between split-top" },
      h("button", { type: "button", class: "btn btn-danger", on: { click: async () => { if (await removeKey(k)) { location.hash = "#/apps"; } } } },
        isAppKey(k) ? "Remove access" : "Delete key"),
      h("button", { type: "submit", class: "btn btn-primary" }, "Save changes")));
  return shell("apps", keyName(k), h("div", { class: "stack-lg" },
    isAppKey(k) ? h("div", { class: "banner" }, h("div", { class: "who" }, a ? h("img", { class: "app-icon", src: a.icon, alt: "" }) : null,
      h("div", {}, h("strong", {}, (a ? a.name : k.app)), h("span", { class: "muted" }, " got this key through Connect on " + fmtDay(k.created_on) + ", for " + keyDomain(k) + "."))),
      a && a.domain ? h("a", { href: "https://" + a.domain, class: "btn btn-secondary btn-sm", target: "_blank", rel: "noopener" }, "Open site", icon("external")) : null) : null,
    h("div", { class: "grid-4" }, statCard("All time", k.spent_micros), statCard("Today", sp.today), statCard("Last 7 days", sp.week), statCard("Last 30 days", sp.month)),
    h("div", { class: "grid-12" },
      h("article", { class: "card col-8" }, h("div", {}, h("h2", { class: "card-title" }, "30-day spending"), h("p", { class: "card-sub" }, "Daily charges for this " + (isAppKey(k) ? "app" : "key"))), spendChart(sp)),
      h("article", { class: "card col-4" }, h("h2", { class: "card-title" }, "Spending by service"), h("div", { class: "list-box" }, svcRows))),
    form), "#/apps");
}

async function saveKey(ev, k) {
  ev.preventDefault();
  const f = ev.target;
  const limit = parseLimit(f.querySelector("#ad-limit").value);
  if (!limit.ok) return flash("The spending limit must be an amount in dollars.", "err");
  const body = { label: f.querySelector("#ad-name").value, limit_micros: limit.value, expires_on: f.querySelector("#ad-exp").value || null };
  try {
    await api("PATCH", "/api/v1/keys/" + encodeURIComponent(k.id), body);
    await loadMe();
    ui.flash = null;
    toast("Saved");
    render();
  } catch (e) { flash(e.message, "err"); }
}

// ── payments ─────────────────────────────────────────────────────────────────

function viewPayments() {
  const list = state.me.topups || [];
  const status = (p) => {
    if (p.status === "settled") return badge("success", "Received");
    if (p.status === "pending") return p.checkout_url
      ? h("a", { href: p.checkout_url, rel: "noopener noreferrer", class: "badge badge-warning" }, "Waiting · open payment page")
      : badge("warning", "Waiting");
    return badge("neutral", p.status === "expired" ? "Expired" : p.status);
  };
  const method = (p) => (p.provider === "btcpay" ? "Bitcoin, Lightning or stablecoin" : p.provider === "fake" ? "Test payment" : p.provider);
  const body = list.length ? h("div", { class: "table-wrap" }, h("table", {},
    h("thead", {}, h("tr", {}, ["Date", "Amount", "Method", "For", "Status"].map((t) => h("th", {}, t)))),
    h("tbody", {}, list.map((p) => h("tr", {},
      h("td", { class: "muted" }, new Date(p.created_at * 1000).toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric" })),
      h("td", { class: "mono" }, money(p.amount_micros)),
      h("td", {}, method(p)),
      h("td", { class: "muted" }, p.app && appById(p.app) ? appById(p.app).name : "Account"),
      h("td", {}, status(p)))))))
    : emptyCard("No payments yet", "Payments you make show up here for 30 days.", h("a", { href: "#/add-credit", class: "btn btn-primary btn-sm" }, "Add credit"));
  return shell("payments", "Payments", h("div", { class: "stack-lg" }, body,
    h("p", { class: "card-sub" }, "Payment records are deleted after 30 days. The credit stays in your balance.")));
}

// ── settings ─────────────────────────────────────────────────────────────────

function viewSettings() {
  const d = state.number;
  const word = d ? d.slice(-4) : "DELETE";
  const del = ui.deleting ? h("div", { class: "stack-lg split-top" },
    h("div", { class: "field" }, h("label", { class: "label", for: "del-confirm" },
      d ? "Type the last 4 digits of your account number (" + word + ") to confirm" : "Type DELETE to confirm"),
      h("input", { id: "del-confirm", class: "input mono", autocomplete: "off", value: ui.deleteInput, placeholder: word,
        on: { input: (e) => { ui.deleteInput = e.target.value; document.getElementById("del-go").disabled = e.target.value.trim() !== word; } } })),
    h("div", { class: "row" },
      h("button", { id: "del-go", type: "button", class: "btn btn-danger", disabled: ui.deleteInput.trim() !== word, on: { click: deleteAccount } }, "Delete my account forever"),
      h("button", { type: "button", class: "btn btn-ghost", on: { click: () => { ui.deleting = false; ui.deleteInput = ""; render(); } } }, "Cancel")))
    : h("button", { type: "button", class: "btn btn-danger", on: { click: () => { ui.deleting = true; render(); } } }, "Delete my account");
  const remembered = d && savedNumbers().includes(d);
  return shell("settings", "Settings", h("div", { class: "stack-lg" },
    h("section", { class: "card" },
      h("div", {}, h("h2", { class: "card-title" }, "Your session"),
        h("p", { class: "card-sub" }, d ? ["Signed in with account number ", h("span", { class: "mono" }, maskNumber(d)), "."] : signedInText() + ".")),
      d ? h("label", { class: "checkline" }, h("input", { type: "checkbox", checked: remembered,
        on: { change: (e) => { if (e.target.checked) rememberNumber(d); else forgetNumber(d); toast(e.target.checked ? "Remembered on this device" : "Forgotten on this device"); } } }),
        h("span", {}, "Remember my account number on this device")) : null,
      h("div", { class: "row" }, h("button", { type: "button", class: "btn btn-secondary", on: { click: signOut } }, "Sign out"))),
    h("section", { class: "card danger-card" },
      h("div", {}, h("h2", { class: "card-title danger-title" }, "Danger zone"),
        h("p", { class: "card-sub" }, "Deleting your account removes its connected apps and keys right away. Any remaining balance (" + money(state.me.balance_micros) + ") is lost. This cannot be undone.")),
      h("div", {}, del))));
}

async function deleteAccount() {
  try {
    await api("DELETE", "/api/v1/me");
    if (state.number) forgetNumber(state.number);
    state.me = null; setCurrent(null);
    ui.deleting = false; ui.deleteInput = "";
    location.hash = "#/signin";
    flash("Your account was deleted.", "ok");
  } catch (e) { flash(e.message, "err"); }
}

// ── Connect (a site opened us with ?connect=<app>) ──────────────────────────

function connectParams() {
  const qs = new URLSearchParams(location.search);
  const app = (qs.get("connect") || "").trim();
  if (app) {
    const req = {
      app,
      origin: (qs.get("origin") || "").trim().replace(/\/+$/, ""),
      services: (qs.get("services") || "").split(",").map((x) => x.trim()).filter(Boolean),
      return_url: (qs.get("return") || "").trim(),
    };
    store.set("pw_connect", JSON.stringify(req));
    return req;
  }
  return null;
}
function endConnect() {
  clearInterval(ui.connectTimer);
  state.connect = null;
  store.del("pw_connect");
  history.replaceState(null, "", "/" + (location.hash || "#/home"));
}
function cancelConnect() {
  if (window.opener) { window.close(); return; }
  const back = state.connect && state.connect.info && state.connect.info.return_url;
  endConnect();
  if (back) { location.assign(back); return; }
  afterSignIn();
}

function existingConnectKey() {
  const c = state.connect.info;
  return (state.me.keys || []).filter((k) => k.app === c.app.id).pop() || null;
}

function viewConnect() {
  const c = state.connect.info;
  if (!c.valid) {
    return authLayout(h("div", { class: "card" },
      h("span", { class: "badge badge-error" }, "Unknown site"),
      h("h1", { class: "display connect-title" }, "This site can't connect to PacketWraith"),
      h("p", { class: "card-sub" }, "We don't recognize the site that sent you here, so nothing was shared. You can close this window."),
      h("button", { type: "button", class: "btn btn-secondary btn-full", on: { click: cancelConnect } }, "Close")),
      (c.apps || []).length ? h("div", { class: "card" }, h("h2", { class: "card-title" }, "Sites that work with PacketWraith"),
        h("div", { class: "list-box" }, c.apps.map((a) => h("div", { class: "list-row" }, h("div", { class: "who" }, h("img", { class: "app-icon", src: a.icon, alt: "" }),
          h("div", {}, h("strong", {}, a.name), h("div", { class: "muted small" }, a.domain))))))) : null);
  }
  if (!state.me) return location.hash === "#/signup" ? viewSignUp() : viewSignIn();
  const domain = host(c.target_origin);
  if (ui.connectDone) return viewConnectDone();
  const me = state.me;
  const low = me.balance_micros < 1e6;
  const old = existingConnectKey();
  const limitInput = h("input", { id: "connect-limit", class: "input mono has-prefix", inputmode: "decimal", placeholder: "No limit", value: ui.connectLimit,
    on: { input: (e) => { ui.connectLimit = e.target.value; } } });
  return authLayout(h("div", { class: "card" },
    h("div", { class: "who" }, h("img", { class: "app-icon-lg", src: c.app.icon, alt: "" }),
      h("div", {}, h("div", { class: "small row" }, h("span", { class: "badge badge-accent" }, "Verified site"), h("span", { class: "mono" }, domain)),
        h("h1", { class: "display connect-title" }, c.app.name + " wants to use your PacketWraith balance"))),
    h("div", { class: "list-box" },
      h("div", { class: "list-row" }, h("span", { class: "muted" }, "Can use"),
        h("div", { class: "row" }, (c.scopes && c.scopes.length ? c.scopes : ["all"]).map((sv) => badge("neutral", sv === "all" ? "All services" : scopeName(sv))))),
      h("div", { class: "list-row" }, h("span", { class: "muted" }, "Signed in"),
        h("span", { class: "row" }, h("span", { class: "mono" }, state.number ? maskNumber(state.number) : signedInText()),
          h("button", { type: "button", class: "icon-btn", on: { click: switchAccount } }, "Switch"))),
      h("div", { class: "list-row" }, h("span", { class: "muted" }, "Balance"),
        h("span", { class: "mono" + (low ? " warn-text" : "") }, money(me.balance_micros)))),
    old ? h("p", { class: "card-sub" }, "Already connected on " + fmtDay(old.created_on) + ". Allowing again gives the site a new key and removes the old one.") : null,
    h("div", { class: "field" }, h("label", { class: "label", for: "connect-limit" }, "Spending limit (optional)"),
      h("div", { class: "input-wrap" }, h("span", { class: "input-prefix" }, "$"), limitInput),
      h("div", { class: "row small" }, "Quick pick:",
        [["", "No limit"], ["0", "Free models only"], ["1", "$1"], ["5", "$5"]].map(([v, t]) =>
          h("button", { type: "button", class: "icon-btn", on: { click: () => { ui.connectLimit = v; render(); } } }, t)))),
    low && state.config.payments ? h("div", { class: "stack-lg split-top" },
      h("div", { class: "row-between" }, badge("warning", "Your balance is low"), h("span", { class: "muted small" }, "Free models work without credit.")),
      h("div", { class: "amt-grid three" }, presets().map((cts) => h("button", { type: "button", class: "amt-btn" + (!ui.custom && ui.amount === cts ? " active" : ""),
        on: { click: () => { ui.custom = false; ui.amount = cts; render(); } } }, centsMoney(cts)))),
      h("button", { type: "button", class: "btn btn-secondary btn-full", disabled: ui.connectPaying,
        on: { click: connectPay } }, ui.connectPaying ? "Waiting for your payment…" : "Pay " + money(ui.amount * 1e4) + " in a new tab")) : null,
    h("div", { class: "stack" },
      h("button", { id: "connect-allow", type: "button", class: "btn btn-primary btn-full", on: { click: approveConnect } }, "Allow and go back to " + domain),
      h("button", { type: "button", class: "btn btn-ghost btn-full", on: { click: cancelConnect } }, "Cancel")),
    h("p", { class: "fine subtle small" }, "The key goes only to " + domain + ". It can't see your account number, payments or other keys. You can remove it any time under Connected apps.")));
}

async function connectPay() {
  ui.custom = false;
  const t = await startTopup({ app: state.connect.info.app.id, newTab: true });
  if (!t) return;
  ui.connectPaying = true;
  ui.flash = { msg: "Pay on the page that opened. This screen updates when the payment arrives." };
  render();
  for (let i = 0; i < 120 && state.connect && ui.connectPaying; i++) {
    await new Promise((r) => setTimeout(r, 5000));
    await loadMe();
    if (state.me && state.me.balance_micros >= 1e6) { ui.connectPaying = false; ui.flash = { msg: "Payment received.", kind: "ok" }; }
    render();
  }
  ui.connectPaying = false;
}

async function approveConnect() {
  const c = state.connect.info;
  const limit = parseLimit(ui.connectLimit);
  if (!limit.ok) return flash("The spending limit must be an amount in dollars.", "err");
  const btn = document.getElementById("connect-allow");
  if (btn) btn.disabled = true;
  try {
    const body = { app: c.app.id, origin: c.target_origin, services: state.connect.req.services, return_url: c.return_url || null };
    if (limit.value !== null) body.limit_micros = limit.value;
    const res = await api("POST", "/api/v1/connect", body);
    const payload = { type: "billing:connected", app: res.app, api_key: res.api_key, balance_micros: res.balance_micros };
    ui.flash = null;
    if (window.opener) {
      window.opener.postMessage(payload, res.target_origin);
      ui.connectDone = { mode: "popup", res };
    } else if (res.return_url) {
      const frag = new URLSearchParams({ billing_key: res.api_key, app: res.app });
      ui.connectDone = { mode: "redirect", res, target: res.return_url.split("#")[0] + "#" + frag.toString() };
    } else {
      ui.connectDone = { mode: "manual", res };
    }
    await loadMe();
    startCountdown();
    render();
  } catch (e) {
    if (btn) btn.disabled = false;
    flash(e.message, "err");
  }
}

function finishConnect() {
  const d = ui.connectDone;
  clearInterval(ui.connectTimer);
  if (d.mode === "popup") { window.close(); return; }
  if (d.mode === "redirect") { store.del("pw_connect"); location.replace(d.target); }
}
function startCountdown() {
  const d = ui.connectDone;
  if (d.mode === "manual") return;
  d.left = 3;
  ui.connectTimer = setInterval(() => {
    d.left -= 1;
    const n = document.getElementById("countdown");
    if (n) n.textContent = "Going back in " + Math.max(0, d.left) + "s";
    if (d.left <= 0) finishConnect();
  }, 1000);
}

function viewConnectDone() {
  const d = ui.connectDone;
  const c = state.connect.info;
  const domain = host(d.res.target_origin);
  if (d.mode === "manual") {
    return authLayout(h("div", { class: "card" },
      h("h1", { class: "display connect-title" }, "Paste this key on " + c.app.name),
      h("p", { class: "card-sub" }, "We couldn't send you back automatically. Copy this one-time key and paste it on " + domain + ". It's shown only once."),
      h("div", { class: "key-display-lg small-key" }, d.res.api_key),
      h("button", { type: "button", class: "btn btn-primary btn-full", on: { click: () => copyText(d.res.api_key, "Key copied") } }, icon("copy"), "Copy key"),
      h("button", { type: "button", class: "btn btn-ghost btn-full", on: { click: () => { endConnect(); afterSignIn(); } } }, "Open my account")));
  }
  return authLayout(h("div", { class: "card center-card" },
    h("div", { class: "ok-ring" }, icon("check")),
    h("div", {}, h("h1", { class: "display connect-title" }, "Connected. Taking you back to " + domain + "…"),
      h("p", { id: "countdown", class: "muted" }, "Going back in " + d.left + "s")),
    h("button", { type: "button", class: "btn btn-primary btn-full", on: { click: finishConnect } }, "Go back now"),
    h("button", { type: "button", class: "btn btn-ghost btn-sm", on: { click: () => {
      clearInterval(ui.connectTimer); ui.connectDone = null; endConnect(); location.hash = "#/apps"; afterSignIn();
    } } }, "Stay here")));
}

// ── payment return (#paid=…) ─────────────────────────────────────────────────

async function watchPayment(id) {
  state.watching = id;
  for (let i = 0; i < 90 && state.watching === id; i++) {
    try {
      const p = await api("GET", "/api/v1/topups/" + encodeURIComponent(id));
      if (p.status === "settled") {
        state.watching = null;
        await loadMe();
        flash("Payment received. Your balance is updated.", "ok");
        const back = state.topup && state.topup.return_url;
        if (back) setTimeout(() => location.assign(back.split("#")[0] + "#paid=" + encodeURIComponent(id)), 1500);
        return;
      }
      if (p.status === "expired") { state.watching = null; return flash("That payment expired. Nothing was charged.", "err"); }
      ui.flash = { msg: "Waiting for your payment to arrive… On-chain Bitcoin can take a few minutes; Lightning is instant.", kind: "warn" };
      render();
    } catch (e) { state.watching = null; return flash(e.message, "err"); }
    await new Promise((r) => setTimeout(r, 5000));
  }
  if (state.watching === id) { state.watching = null; flash("Still waiting. Your balance updates by itself once the payment arrives."); }
}

// ── router ───────────────────────────────────────────────────────────────────

function render() {
  const root = document.getElementById("app");
  let view;
  if (state.connect) view = viewConnect();
  else if (state.topup) view = state.me ? viewTopup() : (location.hash === "#/signup" ? viewSignUp() : viewSignIn());
  else if (!state.me) view = location.hash === "#/signup" ? viewSignUp() : viewSignIn();
  else {
    const route = (location.hash.replace(/^#\/?/, "") || "home").split("/");
    switch (route[0]) {
      case "services": view = viewServices(); break;
      case "add-credit": view = viewAddCredit(); break;
      case "usage": view = viewUsage(); break;
      case "apps": view = route[1] ? viewKeyDetail(decodeURIComponent(route[1])) : viewApps(); break;
      case "payments": view = viewPayments(); break;
      case "settings": view = viewSettings(); break;
      default: view = viewHome();
    }
  }
  root.replaceChildren(view);
  const title = state.connect && state.connect.info && state.connect.info.valid ? "Connect " + state.connect.info.app.name + " · PacketWraith Account" : "PacketWraith Account";
  document.title = title;
}

let lastRoute = "";
window.addEventListener("hashchange", () => {
  const r = location.hash.split("/")[1] || "";
  if (r !== lastRoute) { ui.flash = null; ui.drawer = false; ui.deleting = false; window.scrollTo(0, 0); }
  lastRoute = r;
  if (state.me && !state.usage && !state.connect && !state.topup) loadUsage().then(render);
  else render();
});

async function init() {
  state.number = store.get("pw_current");
  {
    // Back from a GitHub / Google sign-in that did not finish (see oauth_login).
    const qs = new URLSearchParams(location.search);
    if (qs.get("signin") === "failed") {
      ui.oauthFailed = true;
      qs.delete("signin");
      const rest = qs.toString();
      history.replaceState(null, "", location.pathname + (rest ? "?" + rest : "") + location.hash);
    }
  }
  const paid = /^#paid=(pay_[0-9a-zA-Z]+)$/.exec(location.hash);
  try { state.config = Object.assign(state.config, await api("GET", "/api/v1/config")); } catch (_) {}
  ui.amount = presets()[0];

  const req = connectParams();
  if (req) {
    const q = new URLSearchParams({ connect: req.app });
    if (req.origin) q.set("origin", req.origin);
    if (req.services.length) q.set("services", req.services.join(","));
    if (req.return_url) q.set("return", req.return_url);
    let info = { valid: false, apps: state.config.apps };
    try { info = await api("GET", "/api/v1/connect?" + q.toString()); } catch (_) {}
    state.connect = { req, info };
  } else if (location.pathname === "/topup") {
    const qs = new URLSearchParams(location.search);
    const q = new URLSearchParams();
    if (qs.get("app")) q.set("app", qs.get("app"));
    if (qs.get("return")) q.set("return", qs.get("return"));
    let ctx = { app: null, other_apps: [], return_url: null };
    try { ctx = await api("GET", "/api/v1/topup-context?" + q.toString()); } catch (_) {}
    const need = Math.floor(Number(qs.get("need") || "0"));
    state.topup = Object.assign(ctx, { need: Number.isFinite(need) && need > 0 ? need : 0 });
    if (state.topup.need > 0) {
      const match = presets().find((c) => c * 1e4 >= state.topup.need);
      if (match) ui.amount = match;
      else { ui.custom = true; ui.customValue = (Math.min(state.config.max_cents, Math.ceil(state.topup.need / 1e4)) / 100).toFixed(2); }
    }
  }

  await loadMe();
  if (!state.me) setCurrent(null);
  if (paid) {
    history.replaceState(null, "", location.pathname + location.search + (state.topup ? "" : "#/home"));
    if (state.me) watchPayment(paid[1]);
  }
  if (state.me && !state.connect && !state.topup) {
    if (!location.hash || /^#\/(signin|signup)/.test(location.hash)) history.replaceState(null, "", "/#/home");
    await loadUsage();
  }
  lastRoute = location.hash.split("/")[1] || "";
  render();
}

document.addEventListener("DOMContentLoaded", init);
