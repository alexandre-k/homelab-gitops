# Status

_Last updated: 2026-12-15_

## Shared billing ([docs/08](docs/08-billing.md))

| Component | State | Needs from you |
|---|---|---|
| `billing` service (`services/billing`, `apps/billing`) | ✅ deployed (CNPG `billing` DB, mTLS to `llm-gateway`, Connect popup flow + optional OAuth endpoint) | Rebuild/push `billing` image (`build-billing.yaml`); set `OAUTH_ENABLED: "true"` once TinyAuth is configured |
| `tinyauth` OAuth gateway (`apps/tinyauth`) | ⏳ manifests deployed (`auth.home.arpa`), `auth.packetwraith.site` commented out | Set OAuth client IDs/secrets (`just rotate-secret tinyauth-oauth --manual`) and uncomment `auth.packetwraith.site` in `apps/cloudflare/helmrelease.yaml` |
| Public & LAN routes (`pay.packetwraith.site`, `llm.packetwraith.site`, `billing.home.arpa`, `pay.home.arpa`) | ✅ enabled | — |
| BTCPay backend (`PAYMENT_BACKEND=btcpay`) | 🟡 currently pointed at `https://testnet.demo.btcpayserver.org` | For mainnet: set `BTCPAY_URL` + `BTCPAY_STORE_ID` in `apps/billing/configmap.yaml`, `just rotate-secret billing-btcpay-key --manual`, and configure the store webhook |

Known limitations:
- Per-service spend breakdown is stored in Postgres (`LEDGER_DETAIL_DAYS=90`) but not yet exposed in `/api/v1/me` or the customer portal UI.

## LiteLLM proxy & AI bridge (`apps/litellm`, `apps/ai-bridge`)

| Component | State | Needs from you |
|---|---|---|
| `apps/litellm` (replaced `apps/llama-swap`) | ✅ configured (`LITELLM_RUST_FIRST=true`, `LITELLM_OTEL_V2=true`, `STORE_MODEL_IN_DB=True`, CNPG `litellm` DB, `litellm.home.arpa`) | Manage models in `/ui` (`litellm.home.arpa/ui`) or `apps/litellm/configmap.yaml`, and tune `LLM_PRICES` in `apps/ai-bridge/gateway.yaml` |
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
