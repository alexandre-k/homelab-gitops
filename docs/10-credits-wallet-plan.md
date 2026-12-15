# 10 · Shared Prepaid Credits Wallet Plan

Implementation plan for turning `apps/billing` into a shared prepaid credits wallet that any homelab app can connect to in one popup, spend against, and send users back to on `402` via a branded per-app top-up page paid through **BTCPay Server** (Lightning, on-chain BTC, and optional stablecoins — no cards).

---

## 1. Goal & Target Architecture

Any registered app (starting with `trailgraph` and `product-research`) gets a three-step user journey without storing user emails, names, passwords, or IP addresses:

1. **Connect in one popup:** the app calls `connect({app})` (or opens `/`), which opens `https://pay.packetwraith.site/?connect=<id>`, shows only the registered app name and icon, and on confirmation posts `{type: "billing:connected", app, api_key, balance_micros}` via `window.postMessage` strictly to a registered origin for `<id>`.
2. **Spend shared credits:** the user spends from one micro-USD balance across LLM calls (`llm-gateway` → `litellm`) and any future non-LLM services (`billing:8081` over mTLS).
3. **Branded `402` top-up & return:** when out of credit, `billing` and `llm-gateway` return a structured HTTP `402` with `balance_micros` and `topup_url` pointing to `/topup?app=<id>&need=<micros>[&return=<url>]`. The `/topup` page names and displays the originating app, notes that credits work across all other registered apps, preselects the smallest preset covering `need`, redirects through BTCPay Server checkout, waits for settlement, and redirects back to `<return>#paid=<id>` only when `<return>` matches the app's registered return URL prefixes.

```
  browser / app (e.g. trailgraph)
     │
     ├── 1. popup ?connect=<id> ──────────────────────► pay.<zone> (billing :8080)
     │      ◄── postMessage {api_key, balance_micros}     │   AppRegistry + TinyAuth OAuth
     │                                                    │
     ├── 2. /v1/chat/completions (Bearer bk_…) ───────► llm-gateway (ai-bridge :8080)
     │      ◄── 402 {error:{..., balance_micros,          │   │
     │               topup_url}}                          │   ├── mTLS :8081 verify/authorize/capture
     │                                                    │   │   (0-price models use /v1/verify)
     │                                                    │   ▼
     │                                                    │   litellm (ai :4000, LAN-only)
     │                                                    │     ├── LAN llama-swap-upstream
     │                                                    │     └── OpenRouter (:443)
     │                                                    │
     └── 3. /topup?app=<id>&return=<url>&need=<micros> ─► pay.<zone> (billing :8080)
            │                                                 │
            └── wait "settled" ──► <return>#paid=<id> ◄───────┴──► BTCPay Server (BTC-LN / BTC / USDT)
                                                                     ▲ webhook + 30s poller
```

Card payments remain **out of scope** for this rollout. `services/billing/src/pay/` stays provider-neutral (`Provider` enum: `BtcPay`, `Fake`) so a `Stripe` adapter (building on `services/product-research/src/billing/stripe.rs`) can be added later without changing the ledger, portal, or service API.

---

## 2. What Exists Today & Repo Discrepancies

### Current Inventory

| Component | Current implementation | Gap relative to goal |
|---|---|---|
| `services/billing/src/db.rs` | Anonymous 16-digit accounts (`Argon2id` + `ACCOUNT_PEPPER`), `oauth_links`, `bk_` SHA-256 keys (`label`, `services[]`), double-entry micro-USD ledger (`balances` with `CHECK >= 0` on `wallet:*`), `holds`, `payments`, `webhook_events`, daily `retention()` (30d payments, 7d webhooks, 90d ledger compaction, 365d empty-account purge). | `payments` has no `app` column yet for per-app top-up attribution/metrics; `resolve` does not return the API key `label` for `402` `topup_url` attribution. |
| `services/billing/src/app.rs` & `config.rs` | Public router (`:8080`: strict CSP `script-src 'self'`, `X-Requested-With: billing` CSRF guard, `HttpOnly`/`SameSite=Strict` `bs` cookie, TinyAuth `/api/v1/login/oauth` with `sanitize_next`) and internal mTLS router (`:8081`: `/readyz` trial-balance zero-sum check, `/metrics`, `/v1/{verify,authorize,holds/{id}/capture,holds/{id}/release,charge}`). | No `AppRegistry` or `GET /api/v1/apps`; no `/topup` route or `/sdk/v1/billing-connect.js`; `402` returns `topup_url: app.cfg.public_url` instead of `/topup?app=…&need=…`; no per-app `billing_topups_settled_by_app_total` counter. |
| `services/billing/static/` | `index.html`, `app.js`, `app.css`: vanilla JS portal with free-text `?connect=<app>&origin=<origin>&services=<csv>` popup validated only against `CONNECT_ALLOWED_ORIGINS`. | Arbitrary `connect=` text is rendered in the heading; no app icons; no dedicated `/topup` page or reusable JS starter kit. |
| `services/billing/src/pay/` | Provider-neutral `Provider` (`BtcPay`, `Fake`), Greenfield API client (`cancreateinvoice` + `canviewinvoices`), HMAC-SHA256 `BTCPay-Sig` webhook verification + mandatory API re-read + 30 s poller (5 min late-payment sweep for 48 h). | `late_payment_status` marks an invoice `Expired` if any `Invalid` payment attempt exists alongside a `Settled` replacement; see § 3. |
| `apps/billing/` | `configmap.yaml` (`PUBLIC_URL=https://pay.packetwraith.site`, `PAYMENT_BACKEND=btcpay` pointed at `https://testnet.demo.btcpayserver.org`, `TOPUP_PRESETS=500,1000,2000`, `TOPUP_MIN_CENTS=100`, `TOPUP_MAX_CENTS=50000`, `CONNECT_ALLOWED_ORIGINS`, `OAUTH_ENABLED=true`), `certificate.yaml`, `networkpolicy.yaml`, `ingress-lan.yaml`, `ingress-oauth.yaml`, `middleware-tinyauth.yaml`. | Still pointed at `testnet.demo.btcpayserver.org`; uses `CONNECT_ALLOWED_ORIGINS` instead of `APPS_JSON`. |
| `services/product-research/src/{metering.rs,gateway.rs}` & `apps/ai-bridge/gateway.yaml` | `llm-gateway` meters `/v1/{chat/completions,completions,embeddings}` and verifies `/v1/models` against `billing:8081` over mTLS. | (1) `402` puts static `BILLING_PUBLIC_URL` only inside `error.message` instead of structured `balance_micros` + `topup_url`; (2) `hold_amount.max(1)` prevents `$0`-balance keys from calling `openrouter/free`; (3) `Prices::cost` falls back silently to `default=0.20/0.60` for unknown models; (4) upstream `402`s (e.g. OpenRouter owner balance) are passed through verbatim to customers. |
| `apps/litellm/` | LAN-only LiteLLM (`litellm.ai.svc.cluster.local:4000`) routing `lan/default`, `vlm/default`, `openrouter/free` with CNPG `litellm` DB and OTel v2. | No change needed; stays unexposed behind `llm-gateway`. |
| `apps/trailgraph/` | `configmap.yaml` points `VLM_URL` / `VLM_MODELS_URL` to `llm-gateway` and sets `BILLING_CONNECT_URL` (`?connect=trailgraph&origin=https://trailgraph.packetwraith.site&services=llm`). | Keep backward compatibility in `billing` for TrailGraph's current query string for one release; document TrailGraph repo changes as a checklist in `docs/11`. |
| `apps/bitcoind/`, `apps/cln/`, `apps/postgresql/`, `apps/tinyauth/` | `bitcoind` (mainnet, `txindex=1`, `prune=0`, UID 1000), `postgresql` (shared CNPG PG 18, 4 Gi limit), `tinyauth` (`auth.packetwraith.site` routed), `cln` (**currently disabled**). | See discrepancies below. |

### Discrepancies Between Prompt Assumptions & Current Repo State

Please confirm when replying to the Step 1 decisions:

1. **`apps/cln` is currently disabled and unhardened:** `# - cln` is commented out in `apps/kustomization.yaml`, `apps/cln/helmrelease.yaml` has `spec.suspend: true`, `scripts/rotation.yaml` notes `cln-bitcoind-rpc` differs from `bitcoind-rpc`, and `charts/cln/templates/{lightningd,app}.yaml` were skipped during `docs/09-non-root-pods.md` hardening (so re-enabling `apps/cln` for self-hosted BTCPay Option A requires adding PSS `restricted` `securityContext` settings to satisfy `scripts/check-pod-security.py`).
2. **`docs/08-billing.md` topology drift:** `docs/08-billing.md` still describes `llm-gateway` talking directly to `llama-swap`, whereas `apps/ai-bridge/gateway.yaml` already points `LLM_UPSTREAM_URL` at `http://litellm.ai.svc.cluster.local:4000`. Step 1 will refresh `docs/08-billing.md`.
3. **`OAUTH_ENABLED` / `auth.packetwraith.site` already active:** Both `OAUTH_ENABLED: "true"` in `apps/billing/configmap.yaml` and `auth.packetwraith.site` in `apps/cloudflare/helmrelease.yaml` are already enabled on `main` (while `STATUS.md` still mentions `auth.packetwraith.site` as commented out).

---

## 3. Audit of `services/billing/src/pay/btcpay.rs` (Multi-Method & Stablecoin Support)

`services/billing` needs **no currency or exchange-rate code changes** to support Lightning, on-chain BTC, and stablecoins together:

- **USD-denominated invoices:** `BtcPay::create` posts `"amount": cents_to_decimal(usd_cents)` with `"currency": "USD"`, `"metadata": {"orderId": reference, "itemDesc": "Account credit"}`, and `"checkout": {"expirationMinutes": 60, "redirectURL": redirect, "redirectAutomatically": true, "requiresRefundEmail": false}`. Because `checkout.paymentMethods` is omitted, BTCPay presents every enabled store payment method that satisfies the store's **Payment Method Criteria** and quotes conversion rates at checkout.
- **Zero-risk micro-USD ledger:** `Db::settle_payment` credits `payments.amount_micros` (recorded at invoice creation) atomically in one transaction (`asset:btcpay -x`, `wallet:<account> +x`) on `WHERE status IN ('pending', 'expired')`. Exchange-rate rounding on crypto/stablecoin rails stays on BTCPay's side and cannot unbalance `/readyz`.
- **Paid / Processing:** `parse_status` maps `"Settled"` → `PayStatus::Paid` and `"Processing"` (mempool / confirming on BTC or stablecoin L1/L2) → `PayStatus::Processing`. The 30 s poller (`services/billing/src/main.rs`) never auto-expires `Processing` payments.
- **Paid partial (`Expired` + `additionalStatus: "PaidPartial"`):** Maps to `PayStatus::Expired` and is **not** credited automatically. This is especially relevant for stablecoins when an exchange deducts a withdrawal fee from the sent amount. Operations are handled manually (BTCPay refund or `billing grant` for the net received USD).
- **Paid late (`Expired` + `additionalStatus: "PaidLate"`):** Maps to `PayStatus::PaidLate`, triggering `GET /invoices/{id}/payment-methods` and `late_payment_status(&pm)`, which flattens `payments[]` across every payment method on the invoice (unused methods have `payments: []`). The 5-minute late sweep checks recently expired invoices for 48 hours.
- **One refinement to make in Step 1:** In `late_payment_status` (`services/billing/src/pay/btcpay.rs:235`), `payments.iter().any(|p| p["status"] == "Invalid")` returns `PayStatus::Expired` even when a *subsequent* replacement payment (e.g. RBF on-chain or paying via Lightning after an invalidated attempt) has `status == "Settled"`. Because BTCPay only sets `additionalStatus: "PaidLate"` when valid payments cover the full invoice, Step 1 should ignore `Invalid` entries if any `Settled` or `Processing` payment exists on the invoice (with unit tests for multi-method and RBF replacement cases).

---

## 4. Decisions Required Before Step 1 (`DECISIONS FOR ME`)

### Decision 1: Self-hosted BTCPay in-cluster vs. hosted BTCPay instance

| Option | Workloads & RAM | Effort & security surface |
|---|---|---|
| **A. Self-host in-cluster (`apps/btcpay/`)** | `btcpayserver` (~350–700 MiB RSS, `1Gi–1.5Gi` limit) + `nbxplorer` (~200–450 MiB RSS, `512Mi` limit) + CNPG `btcpay`/`nbxplorer` DBs (~50–150 MiB) + re-enabling `apps/cln` `lightningd` (~300–600 MiB RSS) = **~1.2–2.2 GiB RAM** total. | **High:** PSS `restricted` non-root hardening for BTCPay, NBXplorer, and `charts/cln`; 2 CNPG roles/DBs + SOPS secrets + `rotation.yaml` entries; bidirectional NetworkPolicies (`btcpay` ↔ `postgresql`, `bitcoind`, `cln`, `billing`, `traefik`); `btcpay.packetwraith.site` tunnel route with a Traefik path-allowlist middleware (`/i/*`, `/checkout/*`, static assets only) so the BTCPay Admin UI stays LAN-only (`btcpay.home.arpa`); plus Lightning channel/liquidity operations. |
| **B. Trusted hosted BTCPay instance** | **0 MiB** in-cluster (`apps/billing/networkpolicy.yaml` already allows egress `:443`). | **Low:** update `BTCPAY_URL` + `BTCPAY_STORE_ID` in `apps/billing/configmap.yaml`, rotate `billing-btcpay-key` and `billing-btcpay-webhook`, add the store webhook, and update `docs/08-billing.md`. On-chain BTC remains non-custodial using a watch-only xpub/descriptor. |

**Recommendation:** **Option B** if you already operate or trust a hosted BTCPay instance (zero cluster RAM, keeps BTCPay admin surfaces off the homelab tunnel, and moving `BTCPAY_URL` to Option A later is a 2-line ConfigMap change with zero account impact). Choose **Option A** if you want full self-hosted sovereignty on your own `bitcoind` + `cln` now (and confirm whether `apps/cln` should be re-enabled and PSS-hardened).

### Decision 2: First stablecoin network to enable (if any)

| Option / Plugin | Networks & asset | Infrastructure / keys required | Notes |
|---|---|---|---|
| **None (BTC-LN + BTC-CHAIN only)** | Lightning + on-chain BTC | None beyond BTCPay | Simplest launch; zero external RPC or sweep-gas friction. |
| **`BTCPayServer.Plugins.USDt` (`btcpayserver-tether`)** | **USDT** on **Polygon**, **TRON**, or **Ethereum** | Watch-only addresses (no hot wallet keys unless auto-sweep enabled) + external JSON-RPC (Polygon RPC / Alchemy / Infura, or TronGrid `TRON-PRO-API-KEY`). | Per-invoice derived addresses hold 0 native gas: sweeping `$5` top-ups on Ethereum L1 ($1–$10 gas) or TRON (~$1.50–$3.00 TRX energy) is uneconomical. **Polygon** sweep fees are <$0.01. External RPC provider observes derived watch addresses. |
| **Liquid Network (native BTCPay + NBXplorer)** | **L-USDt** (+ L-BTC) | Watch-only blinding key + xpub, **but requires running an `elementsd` node** (~80–150 GB disk, ~1–2 GiB RAM). | Low fees (~$0.01) and no gas-sweep issue, but heavy node footprint and niche wallet adoption. |
| **USDC (via swap plugins)** | USDC → BTC/LN | Third-party swap API (SideShift, FixedFloat, Trocador, OpenReceive). | No native first-party direct-to-wallet USDC watch-only plugin exists in BTCPay; swap providers take ~0.5–1.5% and see invoice amounts. |

**Recommendation:** Start with **none (Bitcoin + Lightning only)** for initial go-live, or if you want one stablecoin rail enabled from day 1 without adding a node or hot keys, enable **USDT on Polygon via `BTCPayServer.Plugins.USDt`** (watch-only + external Polygon RPC, minimum `$5.00`).

### Decision 3: Do credits expire? (Japan Payment Services Act / 資金決済法)

- **Context:** Self-issued prepaid instruments (自家型前払式支払手段) usable only for your own services require statutory registration/reporting and a 50% security deposit once unused balances exceed **¥10,000,000** on **March 31** or **September 30**. Credits valid for **≤ 6 months (180 days)** are exempt regardless of total balance. Today accounts only purge after 365 days idle when empty.
- **Option A — 180-day FIFO expiry:** Add a `credit_lots` table (`expires_at`, `remaining_micros`) populated on each top-up/grant, consume oldest-expiring lots first on `hold`/`charge`, expire unused lots daily in `retention()` (`wallet → revenue:expired`), return next-expiry info in `GET /api/v1/me`, and display the 180-day validity clearly on `/topup` and `/terms`. Unconditionally exempt from PSA filing.
- **Option B — Non-expiring credits + liability alert:** Keep non-expiring balances, export `billing_liability_micros` (`SUM(wallet:*) + SUM(holds)`) on `/metrics`, and alert via Alertmanager well below ¥10M (e.g. `$20,000` USD) ahead of March 31 / September 30.

**Recommendation:** **Option B** while homelab/indie scale is far below ¥10M (best user experience for infrequent apps like TrailGraph, zero expiry surprise, guarded by a Prometheus alert), or **Option A** if you want permanent statutory exemption from day 1 (selecting Option A adds the `credit_lots` schema in Step 3).

### Decision 4: Minimum top-up amount per payment method & checkout default

**Recommendation:**
- Keep `TOPUP_MIN_CENTS: "100"` ($1.00 custom floor) and `TOPUP_MAX_CENTS: "50000"` ($500.00 ceiling) in `apps/billing/configmap.yaml`, with `TOPUP_PRESETS: "500,1000,2500"` ($5, $10, $25) — or keep `"500,1000,2000"` if using a `$20` on-chain floor.
- Configure BTCPay **Store → Settings → Checkout Experience**:
  - **Default payment method:** `BTC-LN` (Lightning)
  - **Payment Method Criteria:**
    - `BTC-LN`: `>= $1.00`
    - Stablecoin (if enabled, e.g. Polygon USDT): `>= $5.00`
    - `BTC-CHAIN` (on-chain BTC): `>= $25.00` (or `$20.00`) so mining/consolidation fees do not eat small top-ups.

---

## 5. Step-by-Step Implementation Plan

Each step is **one PR against `main`** passing `just validate` and `cargo test --locked` in every touched service.

### Step 0 — Plan (PR #1, this PR)
- **Files:** `docs/10-credits-wallet-plan.md`
- **Checks:** `just validate`

### Step 1 — BTCPay in production (PR #2, after Decisions 1, 2, 4)
- **Files (Option B):**
  - `apps/billing/configmap.yaml` (`BTCPAY_URL`, `BTCPAY_STORE_ID`, updated `TOPUP_PRESETS` / `TOPUP_MIN_CENTS` if changed)
  - `services/billing/src/pay/btcpay.rs` (refine `late_payment_status` for RBF/replacement payments + unit tests)
  - `docs/08-billing.md` (update production BTCPay settings, payment method criteria, and `litellm` topology diagram)
- **Files (additional if Option A is chosen):**
  - `apps/btcpay/` (`namespace.yaml`, `configmap.yaml`, `deployment-btcpay.yaml`, `deployment-nbxplorer.yaml`, `service.yaml`, `pvc.yaml`, `networkpolicy.yaml`, `ingress-lan.yaml`, `ingress-public.yaml`, `middleware-checkout-only.yaml`, `btcpay-secrets.sops.yaml`, `kustomization.yaml`)
  - `clusters/prod/btcpay.yaml` (or `apps/kustomization.yaml`)
  - `apps/postgresql/` (`cluster.yaml`, `databases.yaml`, `networkpolicy.yaml`, `btcpay-db-role.sops.yaml`, `nbxplorer-db-role.sops.yaml`)
  - `apps/cln/` & `charts/cln/` (un-suspend and add PSS `restricted` `securityContext`s) + `apps/bitcoind/` (NetworkPolicy/RPC access if needed)
  - `apps/cloudflare/helmrelease.yaml` (`btcpay.packetwraith.site` checkout-only route)
  - `apps/billing/networkpolicy.yaml` (allow egress to `btcpay` namespace)
  - `scripts/rotation.yaml` (register new SOPS secrets)
- **Checks & Acceptance:** `just validate`, `cargo test --locked` in `services/billing`, plus live test with a small Lightning top-up on the real store confirming single credit (webhook + poller race) and `/readyz` zero-sum.

### Step 2 — App registry (PR #3)
- **Files:**
  - `services/billing/src/apps.rs` (new: `AppRegistry`, `RegisteredApp` with DNS-label `id`, `name`, `description`, `icon`, `allowed_origins`, `allowed_return_prefixes`, `default_scopes`; strict parsing & validation at startup)
  - `services/billing/src/config.rs` (parse `APPS_JSON`; remove `CONNECT_ALLOWED_ORIGINS` as primary source)
  - `services/billing/src/app.rs` (`GET /api/v1/apps` returning public `{id, name, description, icon}`; serve `/icons/<file>` from embedded assets; validate connect origins/scopes against `AppRegistry`; map TrailGraph's legacy `?connect=trailgraph&origin=…&services=…` query parameters through the registry for one release)
  - `services/billing/src/main.rs` (`mod apps;`)
  - `services/billing/static/icons/{trailgraph.svg,product-research.svg}` (new embedded SVG icons)
  - `services/billing/static/{index.html,app.js,app.css}` (render registered app name & icon via `textContent`; unknown `connect=` id renders generic ecosystem copy and never echoes raw input or alters `document.title`; `postMessage` only to exact validated origin from `allowed_origins`, never `"*"`)
  - `apps/billing/configmap.yaml` (replace `CONNECT_ALLOWED_ORIGINS` with `APPS_JSON` seeded with `trailgraph` and `product-research`)
- **Checks & Acceptance:** `cargo test --locked` in `services/billing` (registry parsing/validation, unregistered origin rejected, unknown id never echoes or changes title, TrailGraph legacy compat), `just validate`.

### Step 3 — Branded per-app top-up page (PR #4)
- **Files:**
  - `services/billing/src/db.rs` (Migration: `ALTER TABLE payments ADD COLUMN app TEXT;` — validated registry id only, no PII; optional `credit_lots` migration if Decision 3 = Option A)
  - `services/billing/src/app.rs` (`GET /topup`, `GET /topup.js`; validate optional `app` & `return_url` in `POST /api/v1/topups`; pass `/topup?...#paid=<pid>` as BTCPay `redirectURL`; expose `billing_topups_settled_by_app_total{app="..."}` on `:8081/metrics`)
  - `services/billing/static/{topup.html,topup.js}` (new, sharing `/app.css`: `"Add credits for <App Name>"` + icon, one line listing the other registered apps the same credits work in, balance or inline sign-in via 16-digit number / TinyAuth OAuth returning to the same `/topup?...` URL, preselect smallest `TOPUP_PRESETS` covering `need` while allowing any amount in `[TOPUP_MIN_CENTS, TOPUP_MAX_CENTS]`, poll until `settled`, redirect to `<return>#paid=<id>` only after strict prefix + scheme/origin validation; plain-text error reporting for JS errors)
- **Checks & Acceptance:** `cargo test --locked` in `services/billing` (open-redirect tests: other host, `//evil.example`, `javascript:`, `data:`, prefix-confusion `https://trailgraph.packetwraith.site.evil.example/`, `@` userinfo, `\`, encoded `%2f..`, CRLF; migration & per-app metric test), `just validate`, accessibility check matching portal baseline.

### Step 4 — Structured `402` everywhere (PR #5)
- **Files:**
  - `services/billing/src/db.rs` & `services/billing/src/app.rs` (`resolve` returns matched API key `label`; `InsufficientFunds` computes `need = (requested_micros - balance_micros).max(1)` and builds `topup_url` pointing to `/topup?app=<id>&need=<micros>` when key `label` or `service` matches a registered app, or `/topup?need=<micros>`)
  - `services/product-research/src/metering.rs` (forward billing's `topup_url` and return `{"error": {"message", "type": "insufficient_quota", "code": "insufficient_quota", "balance_micros", "topup_url"}}` on HTTP `402`; remove silent `default` fallback in `Prices` and refuse unknown models by default with HTTP `400 model_not_priced`, documenting the refusal-vs-`x-litellm-response-cost` choice in the PR)
  - `services/product-research/src/gateway.rs` (when model cost + fee == `0`, e.g. `openrouter/free`, call `billing.verify` instead of `billing.authorize` so valid keys with `$0` balance succeed; intercept upstream HTTP `402`s from LiteLLM/OpenRouter, release hold, and return `502 upstream_quota_exceeded` instead of telling customers to top up)
  - `apps/ai-bridge/gateway.yaml` (remove `default=0.20/0.60` from `LLM_PRICES` so only explicitly priced models are served)
- **Checks & Acceptance:** `cargo test --locked` in `services/billing` and `services/product-research` (no credit `402`, free model at `$0`, unknown model refused, upstream `402` mapped to `502` with hold released, streaming SSE capture), `just validate`.

### Step 5 — Starter kit for new apps (PR #6)
- **Files:**
  - `services/billing/static/sdk/billing-connect.js` (new, dependency-free, served at `/sdk/v1/billing-connect.js` with `Cross-Origin-Resource-Policy: cross-origin`: `connect({app})`, `topup({app, need, returnUrl})`, `handle402(response)` validating `topup_url` origin before popup/redirect)
  - `services/billing/static/examples/{index.html,example.js}` (minimal working example connecting, calling `llm-gateway`, and handling `402` → `/topup`)
  - `services/billing/src/app.rs` (serve `/sdk/v1/billing-connect.js` and `/examples/*`)
  - `services/product-research/src/gateway.rs` (CORS preflight support on `/v1/*` if needed for browser example calls, constrained to allowed origins or bearer-authenticated API calls)
  - `scripts/new-app.sh` (optional `--billing-app` flag printing a ready-to-paste `APPS_JSON` snippet without modifying `apps/billing/configmap.yaml`)
  - `docs/11-add-an-app-to-the-wallet.md` (onboarding guide for LLM and non-LLM apps, plus the **TrailGraph repository checklist**: forward `402` status/body from VLM proxy, open `topup_url` on `402`, prompt to top up after connect when `balance_micros === 0`, fill model picker from `/v1/models`)
- **Checks & Acceptance:** `cargo test --locked` in `services/billing` (and `services/product-research` if modified), `shellcheck -x scripts/*.sh`, `just validate`, and end-to-end verification of the example against `PAYMENT_BACKEND=fake`.

### Step 6 — Go-live checklist & terms page (PR #7)
- **Files:**
  - `docs/12-credits-go-live.md` (BTCPay store settings checklist, webhook events, 2-permission API key verification, `rotation.yaml` groups, backup/restore for billing + BTCPay DBs, `PaidLate`/`PaidPartial` SOP, refund workflow, Prometheus/Alertmanager alert rules for webhook failures, unsettled holds, `/readyz` zero-sum, and PSA liability threshold)
  - `services/billing/static/terms.html` + `GET /terms` route + footer links in `index.html` and `topup.html` (seller details & terms configurable via non-secret `ConfigMap` values)
- **Checks & Acceptance:** `cargo test --locked` in `services/billing`, `just validate`.

---

## 6. Risks & Mitigations

| Risk | Mitigation |
|---|---|
| **Open redirect via `/topup?return=` or `handle402`** | Validate `return` against registered `allowed_return_prefixes` + exact URL scheme/origin on both server and client; `handle402` only opens `topup_url` if its origin matches the billing portal origin. |
| **XSS or API-key leak via `postMessage`** | Strict CSP (`script-src 'self'`, `frame-ancestors 'none'`), `textContent` only (never `innerHTML`), `postMessage` only to exact registered origins (never `"*"`), unknown `connect=`/`app=` ids never echoed. |
| **Prometheus label cardinality / DB pollution via `app=`** | Drop any `app` query value not found in `AppRegistry` before storing `payments.app` or incrementing per-app metrics. |
| **Silent LLM undercharging on newly added LiteLLM models** | Remove `default` fallback from `LLM_PRICES` in `apps/ai-bridge/gateway.yaml`; unknown models fail closed (`400 model_not_priced`). |
| **OpenRouter owner-balance `402` shown as customer `402`** | `llm-gateway` intercepts upstream `402`, releases the customer's hold, and returns `502 upstream_quota_exceeded`. |
| **Stablecoin exchange-fee short-pays & multi-method late payments** | `PaidPartial` is never auto-credited; `PaidLate` requires settled payments on `/payment-methods` (RBF-safe in Step 1); refund/grant procedure documented in `docs/12`. |
| **Pod memory limit (`64 Mi`) & PSS `restricted`** | Static files and icons embedded with `include_str!`; bounded Argon2id semaphore; non-root UID `65532`, `readOnlyRootFilesystem: true`. |
| **`ACCOUNT_PEPPER` loss/rotation** | Kept `generator: {type: never}` in `scripts/rotation.yaml`; never touched in any PR. |
| **Branch/PR stacking across steps** | Open one PR per step; branch each subsequent step from updated `main` after merge (or explicitly rebase/document if stacked). |
