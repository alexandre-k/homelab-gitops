# Status

_Last updated: 2026-12-15_

## Shared billing & prepaid credits wallet ([docs/08](docs/08-billing.md), [docs/10](docs/10-credits-wallet-plan.md))

| Component | State | Needs from you |
|---|---|---|
| `billing` service (`services/billing`, `apps/billing`) | ✅ deployed through Step 3 (CNPG `billing` DB, mTLS to `llm-gateway`, app registry Connect flow, TinyAuth OAuth login, branded `/topup` page & per-app metrics) | Cut over ConfigMap to self-hosted BTCPay after Step 1 UI setup |
| `apps/btcpay` (BTCPay Server `2.5.0` + NBXplorer `2.6.26`, Bark + Polygon USDT plugins) | ✅ manifests deployed (`btcpay.packetwraith.site` pay-only, `btcpay.home.arpa` LAN admin) | Complete first-run admin/store setup, Bark mainnet backup, NBXplorer watch-only descriptor & Polygon USDT config on `http://btcpay.home.arpa` |
| `tinyauth` OAuth gateway (`apps/tinyauth`) | ⏳ manifests deployed (`auth.home.arpa`), `auth.packetwraith.site` commented out | Set OAuth client IDs/secrets (`just rotate-secret tinyauth-oauth --manual`) and uncomment `auth.packetwraith.site` in `apps/cloudflare/helmrelease.yaml` |
| Public & LAN routes (`pay.packetwraith.site`, `llm.packetwraith.site`, `btcpay.packetwraith.site`, `billing.home.arpa`, `pay.home.arpa`, `btcpay.home.arpa`) | ✅ enabled | — |
| BTCPay backend (`PAYMENT_BACKEND=btcpay`) | 🟡 currently pointed at `https://testnet.demo.btcpayserver.org` (PR #193) while testing | Swap the 2 lines in `apps/billing/configmap.yaml` to `https://btcpay.packetwraith.site` + your Store ID, update `BTCPAY_API_KEY` & `BTCPAY_WEBHOOK_SECRET` via `sops`, and configure the store webhook |

### What Was Completed (Merged PRs)

- **Step 0 — Plan ([PR #186](https://github.com/alexandre-k/homelab-gitops/pull/186), merged)**:
  - Wrote [docs/10-credits-wallet-plan.md](docs/10-credits-wallet-plan.md) with architecture inventory, per-step file plan for Steps 0–6, risks, and finalized operator decisions:
    - Option A self-hosted BTCPay Server + NBXplorer in-cluster with **Bark** (`BTCPayServer.Plugins.Bark`) for mainnet Lightning (`phoenixd` documented as fallback) and **USDT on Polygon** (`BTCPayServer.Plugins.USDt`).
    - Credits do not expire; `billing_liability_micros` is exported so alerting can track balances well below the Japan PSA ¥10M threshold before March 31 / September 30.
    - Top-up limits & minimums: `TOPUP_MIN_CENTS=100` ($1.00), `TOPUP_MAX_CENTS=50000` ($500.00), `TOPUP_PRESETS="500,1000,2500"`, and BTCPay payment-method criteria `$1` Lightning / `$5` Polygon USDT / `$25` on-chain BTC.
- **Step 1 — Self-Hosted BTCPay Server + NBXplorer ([PR #189](https://github.com/alexandre-k/homelab-gitops/pull/189), merged; testnet toggle [PR #193](https://github.com/alexandre-k/homelab-gitops/pull/193), merged)**:
  - Added `apps/btcpay/` manifests (`BTCPay Server 2.5.0` + `NBXplorer 2.6.26`, non-root UID `1654`, read-only rootfs, Pod Security `restricted`), CNPG `btcpay` & `nbxplorer` roles/databases in `apps/postgresql/`, `apps/bitcoind` (`mainnet`) integration, pay-only Cloudflare/Traefik public route `btcpay.packetwraith.site`, and LAN-only admin route `http://btcpay.home.arpa`.
  - Preinstalled `BTCPayServer.Plugins.Bark` (`0.15.2.0`) and `BTCPayServer.Plugins.USDt` (`0.7.11.0`), added SOPS secrets + `scripts/rotation.yaml` entries + bidirectional `NetworkPolicy` rules, hardened multi-method `late_payment_status` (RBF-safe) in `services/billing/src/pay/btcpay.rs`, and updated [docs/08-billing.md](docs/08-billing.md).
  - PR #193 kept `apps/billing/configmap.yaml` temporarily pointed at `https://testnet.demo.btcpayserver.org` while testing, leaving the self-hosted `https://btcpay.packetwraith.site` lines commented directly underneath for a 2-line cutover.
- **Step 2 — App Registry & Verified Connect Flow ([PR #190](https://github.com/alexandre-k/homelab-gitops/pull/190), merged)**:
  - Added `APPS_JSON` registry parsing and validation in `services/billing/src/apps.rs` and `apps/billing/configmap.yaml` (seeded with `trailgraph` and `product-research`), plus `GET /api/v1/apps`, `GET /icons/{name}` (`trailgraph.svg`, `product-research.svg`), and `GET`/`POST /api/v1/connect`.
  - Updated the Connect popup (`?connect=<id>`) to render only the registered app name/icon, `postMessage` only to exact registered origins (never `*`), show a generic `#ecosystem-card` for unknown IDs without echoing raw parameters or mutating `document.title`, and keep backward compatibility with TrailGraph's current connect parameters.
- **Step 3 — Branded Per-App `/topup` Page & Attribution Metrics ([PR #192](https://github.com/alexandre-k/homelab-gitops/pull/192), merged)**:
  - Added static `/topup?app=<id>&return=<url>&need=<micros>` portal page (`topup.html`, `topup.js`, `GET /api/v1/topup-context`) displaying the app icon/heading, other registered apps sharing the wallet, account-number and TinyAuth OAuth login returning to `/topup`, preset preselection covering `need`, checkout status polling, and open-redirect-protected `<return>#paid=<id>` redirect.
  - Added PostgreSQL Migration #3 (`payments.app`) in `services/billing/src/db.rs`, per-app Prometheus counter `billing_topups_settled_by_app_total{app="..."}`, and total customer liability gauge `billing_liability_micros`.
- **Related `llm-gateway` / LiteLLM update ([PR #197](https://github.com/alexandre-k/homelab-gitops/pull/197), merged)**:
  - Added wildcard `*` and `=deny` rules to `LLM_PRICES` (`openrouter/*:free=0/0,openrouter/*=deny`) with `/v1/models` filtering for `bk_` keys, plus aligned `services/product-research/Cargo.toml` with `Cargo.lock`.

### What Remains To Be Done — Engineering Steps (branch from latest `origin/main` before starting Step 4)

- [ ] **Step 4 — Structured `402` Everywhere** (`services/billing`, `services/product-research`, `apps/ai-bridge/gateway.yaml`):
  - Include `app` (from API key label / service) and `need` (missing micro-USD) in `billing`'s `/topup` `topup_url` on `402` responses (`/v1/authorize`, `/v1/charge`) and `/v1/verify`.
  - Return structured OpenAI-style `402` JSON (`{"error": {"message", "type": "insufficient_quota", "code": "insufficient_quota", "balance_micros", "topup_url"}}`) from `llm-gateway` (`services/product-research/src/metering.rs`).
  - Call `/v1/verify` instead of `/v1/authorize` for `$0`-cost models (`openrouter/free`, `openrouter/*:free`) so valid keys with a `$0` balance succeed.
  - Refuse unpriced models by default (remove the `default=0.20/0.60` fallback in `Prices` / `LLM_PRICES` while preserving PR #197's wildcard `*` and `=deny` rules).
  - Shield customers from upstream provider `402`s (release any hold and return `502 upstream_provider_error`, never telling the customer to top up).
  - Minor follow-up from Step 3 review: allow URL-encoded slashes (`%2F`) in the `?query` portion of `return` URLs inside `AppRegistry::validate_return_url` while keeping path/authority `%2f`/`%5c`/`%2e`/`..` blocked.
- [ ] **Step 5 — Starter Kit for New Apps** (`services/billing`, `services/product-research`, `scripts/new-app.sh`, `docs/11-add-an-app-to-the-wallet.md`):
  - Serve versioned `/sdk/v1/billing-connect.js` (`connect`, `topup`, `handle402`) with cross-origin headers.
  - Add a minimal example page under `services/billing/static/examples/` (tested against `PAYMENT_BACKEND=fake`) and CORS `OPTIONS` preflight + headers on `llm-gateway` `/v1/*`.
  - Add an optional `--billing-app` flag to `scripts/new-app.sh` to print a ready-to-paste `APPS_JSON` entry without editing `apps/billing/configmap.yaml`.
  - Write `docs/11-add-an-app-to-the-wallet.md`, including the TrailGraph repository checklist.
- [ ] **Step 6 — Go-Live Checklist, `/terms` Page & Operational Metrics** (`services/billing`, `apps/billing/configmap.yaml`, `docs/12-credits-go-live.md`):
  - Serve public `/terms` seller details & terms page (`SELLER_NAME`, `SELLER_CONTACT`, `SELLER_JURISDICTION`) and link it from portal and `/topup` footers.
  - Export `billing_webhook_errors_total` and `billing_expired_holds_released_total` on `:8081/metrics`.
  - Write `docs/12-credits-go-live.md` (BTCPay store setup, webhook events, 2-permission API key, rotation table, CNPG + Bark seed backups, `PaidLate`/`PaidPartial` SOP, refund workflow, Prometheus & Japan PSA ¥10M alerts).

### What Remains To Be Done — Manual Operator Actions (Post-Deploy / Cutover)

- [ ] Complete initial BTCPay admin & store creation on `http://btcpay.home.arpa` (buyer email collection OFF, 60m invoice expiry, Bark mainnet Lightning default + offline mnemonic backup, NBXplorer watch-only BTC descriptor, Polygon USDT watch-only address + JSON-RPC, Payment Method Criteria `$1` LN / `$5` Polygon USDT / `$25` on-chain BTC).
- [ ] Create BTCPay webhook (`http://billing.billing.svc.cluster.local:8080/api/v1/webhooks/btcpay`, 4 invoice events: `InvoiceSettled`, `InvoiceProcessing`, `InvoiceExpired`, `InvoiceInvalid`) and single-store 2-permission API key (`btcpay.store.cancreateinvoice`, `btcpay.store.canviewinvoices`); store `BTCPAY_API_KEY` and `BTCPAY_WEBHOOK_SECRET` in `apps/billing/billing-secrets.sops.yaml`.
- [ ] Swap `BTCPAY_URL` and `BTCPAY_STORE_ID` in `apps/billing/configmap.yaml` from the testnet demo values to `https://btcpay.packetwraith.site` and the real mainnet Store ID.
- [ ] Apply the TrailGraph frontend/proxy checklist in the external TrailGraph repository once Step 5 lands.

Known limitations:
- Per-service spend breakdown is stored in Postgres (`LEDGER_DETAIL_DAYS=90`) but not yet exposed in `/api/v1/me` or the customer portal UI.

## LiteLLM proxy & AI bridge (`apps/litellm`, `apps/ai-bridge`)

| Component | State | Needs from you |
|---|---|---|
| `apps/litellm` (replaced `apps/llama-swap`) | ✅ configured (`LITELLM_RUST_FIRST=true`, `LITELLM_OTEL_V2=true`, `STORE_MODEL_IN_DB=True`, CNPG `litellm` DB, `litellm.home.arpa`, `openrouter/*` discovery via PR #197) | Manage models in `/ui` (`litellm.home.arpa/ui`) or `apps/litellm/configmap.yaml`, and tune `LLM_PRICES` in `apps/ai-bridge/gateway.yaml` |
| Shared `llm-gateway` ↔ `litellm` key & OpenRouter key | ⏳ secrets registered in `scripts/rotation.yaml` (`OPENROUTER_API_KEY` is `REPLACE_ME`) | Run `just rotate-secret llm-upstream-api-key` and `just rotate-secret litellm-openrouter-api-key --manual` |
| Grafana / OTel observability (`ServiceMonitor`, OTLP HTTP → Tempo/Prometheus/Loki, `LiteLLM Proxy` dashboard) | ✅ wired in `apps/litellm` and `apps/monitoring/dashboards/litellm.json` | — |
| Workstation heartbeat (`scripts/sync-llm-endpoint.sh`) | ✅ script ready | Ensure systemd user timer runs on `192.168.8.176` with `UPSTREAM_SYNC_TOKEN` |

## LAN ingresses (`*.home.arpa`)

| Component | State | Needs from you |
|---|---|---|
| Traefik `*.home.arpa` routes for all active HTTP/API services (`ClusterIP`, zero `NodePort`s) | ✅ configured across `apps/*` | Use router DNS (`*.home.arpa` → node LAN IP) |
| LAN HTTPS (`vault.home.arpa`, `vaultwarden.home.arpa`, `liana.home.arpa`, `immich.home.arpa`) | ✅ signed by `home-arpa-ca-issuer` | Trust `home-arpa-ca-secret` (`ca.crt`) on LAN client devices to avoid browser warnings |

## PR automation & deployment controls

| Component | State | Needs from you |
|---|---|---|
| Renovate squash auto-merge (`renovate.json`, `.github/workflows/renovate-automerge.yml`) | ✅ implemented | Repo settings: allow auto-merge, let Actions approve PRs, required checks incl. `freeze-gate` ([01 § 4](docs/01-getting-started-and-gitops-basics.md#4-repository-settings)) |
| Matrix PR notifications (`.github/workflows/matrix-pr-notify.yml`) | ✅ implemented, idle until configured | `#homelab-prs` room + bot + GitHub secrets ([01 § 1–2](docs/01-getting-started-and-gitops-basics.md#setup-matrix-pr-room--chat-controls-one-time)) |
| Matrix `!merge` / `!emergency-stop` / `!resume` (`sec-sentinel` `/sync` listener) | ✅ implemented | `MATRIX_*` + `GH_CONTROL_TOKEN` in `apps/security/sec-sentinel-secrets.sops.yaml` (placeholders `REPLACE_ME` = disabled) |
| `sec-sentinel` (`0.1.0-6552c7c0`), Grafana dashboard, LAN API/MCP (`sec-sentinel.home.arpa`), CLI `just merge-pr` / `emergency-stop` / `resume-deployments` | ✅ deployed | `gh auth login` + kubectl context for CLI controls |

Known limitations:
- The Matrix command room must be **unencrypted** (no E2EE in the bot, by design).
- Merges made with `GITHUB_TOKEN` don't trigger push workflows; set `GH_CONTROL_TOKEN` so auto-merges run with the PAT.

## product-research ([docs/07](docs/07-product-research-mcp-and-billing.md))

| Component | State | Needs from you |
|---|---|---|
| `product-research` (`0.1.0-c17002a3`), Flux `Kustomization`, LAN UI/MCP (`product-research.home.arpa`) | ✅ deployed | Password: `just pr-secret UI_ADMIN_PASSWORD` |
| Search backends (`SEARXNG_URL` / Brave key) | ✅ code; ⚪ none configured | Configure `SEARXNG_URL` or a Brave key |
| Legacy local billing (`PAYMENT_BACKEND=none`, SQLite ledger) | ✅ code; ⚪ off | Configure a backend or migrate to `apps/billing` before uncommenting `research.packetwraith.site` |
