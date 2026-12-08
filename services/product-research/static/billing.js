// Admin billing page (LAN-only, Basic-auth protected when UI_ADMIN_PASSWORD is set).
"use strict";

const $ = (id) => document.getElementById(id);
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
  const body = (r.headers.get("content-type") || "").includes("json") ? await r.json() : await r.text();
  if (!r.ok) throw new Error((body && body.error) || r.statusText);
  return body;
}
const when = (ts) => (ts ? new Date(ts * 1000).toLocaleString() : "");
const btn = (label, fn) => {
  const b = el("button", label);
  b.type = "button";
  b.addEventListener("click", async () => {
    b.disabled = true;
    try {
      await fn();
    } catch (e) {
      alert(e.message);
    } finally {
      b.disabled = false;
    }
  });
  return b;
};

function table(id, headers, rows) {
  const t = $(id);
  t.replaceChildren();
  const tr = el("tr");
  for (const h of headers) tr.appendChild(el("th", h));
  const thead = el("thead");
  thead.appendChild(tr);
  t.appendChild(thead);
  const tb = el("tbody");
  for (const r of rows) {
    const row = el("tr");
    for (const c of r) {
      const td = el("td");
      if (c instanceof Node) td.appendChild(c);
      else td.textContent = c === null || c === undefined ? "" : String(c);
      row.appendChild(td);
    }
    tb.appendChild(row);
  }
  if (!rows.length) {
    const row = el("tr");
    const td = el("td", "none yet", "muted");
    td.colSpan = headers.length;
    row.appendChild(td);
    tb.appendChild(row);
  }
  t.appendChild(tb);
}

function tile(label, value) {
  const d = el("div", null, "tile");
  d.appendChild(el("span", label, "muted"));
  d.appendChild(el("strong", value));
  return d;
}

async function load() {
  const d = await api("/ui/api/billing/overview");
  const a = d.stats.accounts || {};
  const c = d.config;
  const tiles = $("tiles");
  tiles.replaceChildren(
    tile("Lightning received (credits)", a["asset:lightning"] || 0),
    tile("On-chain received", a["asset:bitcoin"] || 0),
    tile("Fiat received (Stripe/PayPay)", (a["asset:stripe"] || 0) + (a["asset:paypay"] || 0)),
    tile("Usage revenue", a["revenue:usage"] || 0),
    tile("L402 revenue", a["revenue:l402"] || 0),
    tile("Customer balances owed", d.stats.outstanding_customer_credits),
    tile("Calls / credits (24 h)", `${d.stats.last_24h.calls} / ${d.stats.last_24h.credits}`),
    tile("Ledger trial balance", d.trial_balance === 0 ? "0 ✓" : String(d.trial_balance) + " ✗"),
  );
  $("config").textContent =
    `Billing ${c.billing_enabled ? "on" : "OFF"} · backend ${c.payment_backend} · L402 ${c.l402 ? "on" : "off"} · ` +
    `1 credit = ${c.msat_per_credit} msat · Stripe ${c.stripe ? "on" : "off"} · PayPay ${c.paypay ? "on" : "off"} · ` +
    `internal tokens ${c.internal_tokens} · public UI ${c.public_ui ? "ON" : "off"}`;

  table(
    "keys",
    ["Label", "Prefix", "Balance", "Created", "Last used", "Status", ""],
    d.keys.map((k) => {
      const actions = el("span", null, "actions");
      if (!k.revoked_at) {
        actions.append(
          btn("Grant", async () => {
            const n = parseInt(prompt("Credits to grant", "1000") || "0", 10);
            if (n > 0) await api(`/ui/api/billing/keys/${k.id}/grant`, { method: "POST", body: JSON.stringify({ credits: n }) });
            load();
          }),
          btn("LN top-up", async () => {
            const n = parseInt(prompt("Credits to invoice", "1000") || "0", 10);
            if (!(n > 0)) return;
            const p = await api(`/ui/api/billing/keys/${k.id}/topup`, { method: "POST", body: JSON.stringify({ amount: n, method: "lightning" }) });
            prompt("Lightning invoice (credits on payment)", p.payment_request || p.checkout_url || "");
            load();
          }),
          btn("Revoke", async () => {
            if (confirm(`Revoke ${k.prefix}…? Its balance becomes unusable.`)) {
              await api(`/ui/api/billing/keys/${k.id}/revoke`, { method: "POST" });
              load();
            }
          }),
        );
      }
      return [k.label, k.prefix + "…", k.balance, when(k.created_at), when(k.last_used_at), k.revoked_at ? "revoked" : "active", actions];
    }),
  );

  table(
    "pricing",
    ["Endpoint", "Base credits", "Per 1k tokens", "Max credits", ""],
    d.pricing.map((p) => {
      const inp = (v) => {
        const i = el("input");
        i.type = "number";
        i.min = "0";
        i.value = v;
        i.className = "num";
        return i;
      };
      const [b, t, m] = [inp(p.base_credits), inp(p.per_1k_tokens), inp(p.max_credits)];
      const save = btn("Save", async () => {
        await api("/ui/api/billing/pricing", {
          method: "PUT",
          body: JSON.stringify({ endpoint: p.endpoint, base_credits: +b.value, per_1k_tokens: +t.value, max_credits: +m.value }),
        });
        load();
      });
      return [p.endpoint, b, t, m, save];
    }),
  );

  table(
    "payments",
    ["Created", "Provider", "Backend", "Purpose", "Amount", "Credits", "Status", ""],
    d.payments.map((p) => [
      when(p.created_at),
      p.provider,
      p.backend,
      p.purpose,
      `${p.amount_minor} ${p.currency}`,
      p.credits_granted,
      p.status,
      p.status === "pending"
        ? btn("Check", async () => {
            await api(`/ui/api/billing/payments/${p.id}/refresh`, { method: "POST" });
            load();
          })
        : "",
    ]),
  );

  table(
    "usage",
    ["Time", "Payer", "Endpoint", "Model", "Tokens in/out", "Credits", "Status", "ms"],
    d.stats.recent_usage.map((u) => [when(u.ts), u.payer, u.endpoint, u.model, `${u.prompt_tokens}/${u.completion_tokens}`, u.credits, u.status, u.duration_ms]),
  );
}

let lastInvoice = null;
let lastMac = null;

document.addEventListener("DOMContentLoaded", () => {
  $("reload").addEventListener("click", () => load().catch((e) => alert(e.message)));
  $("key-form").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    try {
      const r = await api("/ui/api/billing/keys", {
        method: "POST",
        body: JSON.stringify({ label: $("key-label").value, grant: parseInt($("key-grant").value || "0", 10) }),
      });
      const p = $("new-key");
      p.hidden = false;
      p.textContent = `New key (shown once, copy it now): ${r.api_key}  · balance ${r.balance}`;
      load();
    } catch (e) {
      alert(e.message);
    }
  });
  $("l402-form").addEventListener("submit", async (ev) => {
    ev.preventDefault();
    try {
      const r = await api("/ui/api/billing/l402/test", {
        method: "POST",
        body: JSON.stringify({ endpoint: $("l402-endpoint").value, depth: $("l402-depth").value }),
      });
      lastInvoice = r.invoice;
      lastMac = r.macaroon;
      $("l402-out").hidden = false;
      $("l402-amount").textContent = `${r.credits} credits = ${r.amount_sat} sats`;
      $("l402-invoice").value = r.invoice;
      $("l402-mac").value = r.macaroon;
      $("l402-curl").value = r.curl;
      $("l402-pay").hidden = !r.fake_backend;
      $("l402-preimage").hidden = true;
    } catch (e) {
      alert(e.message);
    }
  });
  $("l402-pay").addEventListener("click", async () => {
    try {
      const r = await api("/ui/api/billing/l402/fake-pay", { method: "POST", body: JSON.stringify({ invoice: lastInvoice }) });
      $("l402-preimage").hidden = false;
      $("l402-preimage").textContent = `Preimage: ${r.preimage}`;
      $("l402-curl").value = $("l402-curl").value.replace("<PREIMAGE_HEX>", r.preimage);
    } catch (e) {
      alert(e.message);
    }
  });
  load().catch((e) => alert(e.message));
});
