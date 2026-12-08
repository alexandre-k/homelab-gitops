# Status

_Last updated: 2026-12-08_

## PR automation & deployment controls

| Component | State | Needs from you |
|---|---|---|
| Renovate squash auto-merge (`renovate.json`, `.github/workflows/renovate-automerge.yml`) | ✅ implemented | repo settings: allow auto-merge, let Actions approve PRs, required checks incl. `freeze-gate` ([01 § 4](docs/01-getting-started-and-gitops-basics.md#4-repository-settings)) |
| Matrix PR notifications (`.github/workflows/matrix-pr-notify.yml`) | ✅ implemented, idle until configured | `#homelab-prs` room + bot + GitHub secrets ([01 § 1–2](docs/01-getting-started-and-gitops-basics.md#setup-matrix-pr-room--chat-controls-one-time)) |
| Matrix `!merge` / `!emergency-stop` / `!resume` (sec-sentinel `/sync` listener) | ✅ implemented, about +2 MB RSS (≈3 MB total) | `MATRIX_*` + `GH_CONTROL_TOKEN` in `apps/security/sec-sentinel-secrets.sops.yaml` (placeholders `REPLACE_ME` = disabled) |
| Hermes tools `approve_pr` / `emergency_stop` / `resume_deployments` | ✅ via the sec-sentinel MCP server + skill | — |
| CLI `just merge-pr` / `just emergency-stop` / `just resume-deployments` (`scripts/deploy-control.sh`) | ✅ | `gh auth login`, kubectl context |
| *Emergency control* workflow (`.github/workflows/emergency-control.yml`) | ✅ | `GH_CONTROL_TOKEN` repository secret |
| sec-sentinel image | ⏳ must be built once | push to `main` runs `build-sec-sentinel.yaml`, which pins the digest |

Known limitations:
- The command room must be **unencrypted** (no E2EE in the bot, by design).
- Merges made with `GITHUB_TOKEN` don't trigger push workflows. Set `GH_CONTROL_TOKEN` so
  auto-merges run with the PAT.
- `actionlint` hasn't been run on the workflows yet. They pass structural checks, SHA
  pinning and shellcheck of every `run:` block.

## product-research & LLM bridge ([docs/07](docs/07-product-research-mcp-and-billing.md))

| Component | State | Needs from you |
|---|---|---|
| `product-research` service (`services/product-research`, Rust; 23 unit tests) | ✅ implemented; smoke-tested locally against a mock llama-swap: ~4 MB RSS, 4.3 MB static binary | — |
| Image (`build-product-research.yaml`) | ⏳ must be built once | merge to `main`; the workflow pins the digest into both Deployments |
| Flux wiring (`clusters/prod/product-research.yaml`: `ai-bridge`, `product-research`) | ✅ own Kustomizations + health checks, `prune: true` | create `/external/app-data/product-research` (owner 65532) on the node |
| Private web UI (`/ui`, `/ui/billing`), LAN ingress `product-research.home.arpa` | ✅ tunnel traffic gets 404; Basic auth | password: `just pr-secret UI_ADMIN_PASSWORD` |
| MCP `/mcp` (`research_product`, `compare_products`, `list_available_models`) | ✅ Streamable HTTP + SSE progress | wire Hermes (docs/07 § 1) |
| Search backends (SearXNG / Brave / MCP) | ✅ code; ⚪ none configured | `SEARXNG_URL` or a Brave key |
| Billing: ledger, prepaid keys, L402, CLN / BTCPay / LNbits adapters | ✅ code; ⚪ `PAYMENT_BACKEND=none` | choose a backend + credentials (docs/07 § 3) |
| Stripe / PayPay adapters + webhooks | ✅ code, off (`ENABLE_STRIPE` / `ENABLE_PAYPAY=false`) | accounts + keys when wanted |
| `ai-bridge`: `llama-swap-upstream` + `llm-gateway` (proxy, heartbeat webhook, LAN probe) | ✅ | — |
| Workstation heartbeat (`scripts/sync-llm-endpoint.sh`) | ✅ script | install on 192.168.8.176 + copy the token (docs/07 § 2) |
| Public routes `research.<zone>`, `llm.<zone>` | ⚪ commented out in `apps/cloudflare/helmrelease.yaml` | uncomment when ready |

Known limitations:
- Not yet exercised against a real cluster, real llama-swap or a real Lightning node:
  CLN/BTCPay/LNbits/Stripe/PayPay adapters are written to their documented APIs and
  only unit-tested (signatures, parsing, macaroons, BOLT11).
- `flux-local`, `kustomize`, `helm` and `kubeconform` weren't installed locally. The new
  manifests were checked with kustomize v5.7.1 + kubeconform v0.7.0 containers;
  flux-local runs in CI.
- `llama.packetwraith.site` still exposes the in-cluster llama-swap without authentication.
- The ledger is on a Retain PV, not an `emptyDir`: an `emptyDir` would wipe paid
  customer balances on every reschedule.
