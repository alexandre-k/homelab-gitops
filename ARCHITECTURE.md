# Architecture

Single-node k3s homelab, fully reconciled from this repository by Flux.
Day-to-day procedures: [OPERATIONS.md](OPERATIONS.md). Current state: [STATUS.md](STATUS.md).

## Reconciliation layers

```
flux-system (GitRepository main, 1 min)
 ├─ app-data-storage            Layer 0: `app-data` StorageClass (local-path at home, PD on GKE)
 └─ infrastructure              Layer 1: cert-manager, CNPG, external-dns, Reloader, Tetragon, Traefik config
     └─ infrastructure-config   Layer 2: ClusterIssuers (home-arpa-ca-issuer, internal-services-ca-issuer)
         ├─ apps                Layer 3: ./apps (apps/kustomization.yaml), wait: true, prune: true
         ├─ billing             Layer 3b: ./apps/billing (own health check)
         ├─ ai-bridge           Layer 3b: ./apps/ai-bridge (own health check on llm-gateway)
         ├─ product-research    Layer 3b: ./apps/product-research (own health check)
         └─ tailscale           (in clusters/disabled/) Tailscale operator (needs OAuth Secret)
             └─ tailnet         ./apps/tailnet (bitcoind + Fulcrum on the tailnet)
```

Everything is `prune: true`: deleting a manifest from Git deletes the resource from the cluster. Workloads with self-built images or independent rollouts (`billing`, `ai-bridge`, `product-research`) have separate Flux `Kustomization`s so a failing rollout cannot block the shared `apps` layer.

## Service exposure overview

- **Public internet (`*.packetwraith.site`)**: **Only** routes listed in [apps/cloudflare/helmrelease.yaml](apps/cloudflare/helmrelease.yaml) (`spec.values.routes`) are exposed through the `cloudflared` tunnel, with `external-dns` (`policy: sync`) managing the proxied CNAME and TXT ownership records automatically.
- **Local LAN (`*.home.arpa`)**: Every active HTTP/API service is reachable on standard ports `80`/`443` via Traefik (`ClusterIP` services only; zero `NodePort`s). AdGuard Home on the router answers `*.home.arpa` with the node's LAN IP.

### Exposed publicly (Cloudflare Tunnel) + locally (`*.home.arpa`)

| App | Public URL (`*.packetwraith.site`) | Local LAN URL (`*.home.arpa`) | Notes |
|---|---|---|---|
| `vaultwarden` | `https://vault.packetwraith.site` (`edge: true`) | `https://vault.home.arpa`, `https://vaultwarden.home.arpa` | LAN uses `home-arpa-ca-issuer` TLS + HTTP→HTTPS redirect (WebCrypto requires HTTPS) |
| `immich` | `https://immich.packetwraith.site` | `https://immich.home.arpa` | LAN uses `home-arpa-ca-issuer` TLS (`immich-home-arpa-tls`) |
| `fulcrum` | `https://fulcrum.packetwraith.site` (HTTP stats) & `tcp://electrum.packetwraith.site:50001` | `http://fulcrum.home.arpa` (HTTP stats) | Electrum TCP remains on `:50001` |
| `attest-gate` (ns `firebase`) | `https://attest-gate.packetwraith.site` (`edge: true`) | `http://attest-gate.home.arpa` | Android/GrapheneOS attestation gateway |
| `matrix` (Continuwuity) | `https://matrix.packetwraith.site` | `http://matrix.home.arpa` | Matrix homeserver (`:8008`) |
| `hermes-agent` | `https://hermes.packetwraith.site` | `http://hermes.home.arpa` | Public `:8008`; LAN dashboard `:9119` |
| `billing` | `https://account.packetwraith.site` (`edge: true`; old `pay.` redirects pages) | `http://billing.home.arpa`, `http://account.home.arpa`, `http://pay.home.arpa` | Portal `:80` only; `:8081` service API is never exposed |
| `ai-bridge` (`llm-gateway`) | `https://llm.packetwraith.site` (`edge: true`) | `http://llm.home.arpa`, `http://llm-bridge.home.arpa` | Metered via `billing`; `/internal/*` blocked on public hosts |
| `trailgraph` | `https://trailgraph.packetwraith.site` (`edge: true`) | `http://trailgraph.home.arpa` | Browser-storage mode; VLM scans billed to visitor's key |
| `liana-web` | `https://liana.packetwraith.site` (`edge: true`) | `https://liana.home.arpa` | Put behind Cloudflare Access; GET-only `/node/rest/*` + `sendrawtransaction`-only RPC user |

### Local LAN only (`*.home.arpa`, not in Cloudflare Tunnel)

| App | Local LAN URL (`*.home.arpa`) | Notes |
|---|---|---|
| `litellm` (ns `ai`) | `http://litellm.home.arpa` | Master-key protected; backed by CNPG `litellm` DB (`STORE_MODEL_IN_DB=True` for `/ui`); public callers only reach it via `llm-gateway` |
| `tinyauth` | `http://auth.home.arpa` | Optional OAuth ForwardAuth gateway (`auth.packetwraith.site` commented out until OAuth credentials are set) |
| `karakeep` | `http://karakeep.home.arpa` | Opt-in `karakeep.packetwraith.site` is commented out until admin user exists and `DISABLE_SIGNUPS: "true"` |
| `rustical` | `https://rustical.home.arpa` | Calendars + task lists (CalDAV) and contacts (CardDAV). No sign-up page; apps sign in with per-device app tokens. Opt-in `rustical.packetwraith.site` is commented out until your account exists |
| `vikunja` | `http://vikunja.home.arpa` | Tasks + CalDAV (`/dav/`). Opt-in `vikunja.packetwraith.site` is commented out until your account exists and `VIKUNJA_SERVICE_ENABLEREGISTRATION: "false"` |
| `product-research` | `http://product-research.home.arpa` | `/ui/` returns 404 on tunnel traffic unless `ENABLE_PUBLIC_UI=true`; opt-in `research.packetwraith.site` commented out until `PAYMENT_BACKEND` is set |
| `bitcoind` | `http://bitcoind.home.arpa` | Authenticated JSON-RPC and read-only `/rest/...` (`:8332`, `rpcallowip=10.42.0.0/16`) |
| `bark-wallet` | `http://bark.home.arpa` (UI), `http://bark-api.home.arpa` (API) | Web UI (`:4004`) and REST API (`:4001`) |
| `monitoring` | `http://grafana.home.arpa`, `http://prometheus.home.arpa`, `http://alertmanager.home.arpa`, `http://loki.home.arpa`, `http://tempo.home.arpa`, `http://otel.home.arpa` | `otel.home.arpa` targets `otel-collector:4318` (OTLP HTTP) |
| `security` (`sec-sentinel`) | `http://sec-sentinel.home.arpa` | `/mcp` and `/api/*` require `Authorization: Bearer <SENTINEL_API_TOKEN>` |

### Cluster-internal only & disabled apps

- **Cluster-internal only:** `postgresql` (`postgres-rw.postgresql.svc.cluster.local:5432`, shared CloudNativePG cluster) and `billing` internal service API (`https://billing.billing.svc.cluster.local:8081`, mTLS + `SERVICE_TOKEN_*`).
- **Disabled / not in active reconcile:** `bisq2`, `cln`, `forgejo`, `martin`, `peer-observer-exporter`, `robosats` (commented out in [apps/kustomization.yaml](apps/kustomization.yaml)), and `tailscale` (in [clusters/disabled/tailscale.yaml](clusters/disabled/tailscale.yaml)).

## AI, LLM & shared billing stack

```
customer ──► account.packetwraith.site ──► billing :8080 ──► BTCPay checkout (Lightning / BTC / USDT)
                                           ▲
OpenAI client ─► llm.packetwraith.site ────┼── mTLS (:8081 authorize/capture)
                                           │
                                    llm-gateway (ai-bridge)
                                           │
                                           ▼
                                    litellm (ai :4000) ──► OTel v2 (:4318) ──► otel-collector (Tempo/Prom/Loki)
                                      ├── LAN: llama-swap-upstream.ai-bridge ──► 192.168.8.176:8080
                                      └── Internet: OpenRouter / external APIs (:443)
```

- **billing** ([apps/billing](apps/billing/kustomization.yaml), [docs/08-billing.md](docs/08-billing.md)): anonymous 16-digit accounts (Argon2id + `ACCOUNT_PEPPER`), optional TinyAuth OAuth login (`/api/v1/login/oauth`), popup Connect flow (`CONNECT_ALLOWED_ORIGINS`), micro-USD double-entry ledger on shared CNPG Postgres, `bk_` scoped API keys, and BTCPay webhooks/poller.
- **ai-bridge (`llm-gateway`)** ([apps/ai-bridge](apps/ai-bridge/kustomization.yaml)): meters public/LAN requests against `billing` via mTLS, blocks `/internal/*` on `PUBLIC_HOST_SUFFIXES`, and tracks workstation IP updates via `scripts/sync-llm-endpoint.sh`.
- **litellm** ([apps/litellm](apps/litellm/kustomization.yaml)): replaces the in-cluster `llama-swap` deployment; backed by CNPG `litellm` DB (`STORE_MODEL_IN_DB=True` for `/ui`), routing between LAN `llama-swap` and OpenRouter while exporting OTLP telemetry (`Tempo`, `Loki`, `Prometheus`) and `/metrics` (`ServiceMonitor`).
- **product-research** ([apps/product-research](apps/product-research/kustomization.yaml), [docs/07-product-research-mcp-and-billing.md](docs/07-product-research-mcp-and-billing.md)) and **hermes-agent** ([apps/hermes-agent](apps/hermes-agent/kustomization.yaml)): MCP research service (still on its own SQLite ledger) and chat agent consuming `sec-sentinel` and `product-research` MCP tools.

## Security architecture & good-to-know

1. **Single public choke point & sanitized edge logs (`edge: true`):** Nothing is reachable from the internet unless listed in [apps/cloudflare/helmrelease.yaml](apps/cloudflare/helmrelease.yaml). Setting `edge: true` routes tunnel traffic through Traefik so [infrastructure/traefik/helmchartconfig.yaml](infrastructure/traefik/helmchartconfig.yaml) writes JSON access logs keeping `CF-Connecting-IP`, `CF-IPCountry`, and `User-Agent` for `sec-sentinel`, while dropping `Authorization`, `Cookie`, and all other headers.
2. **Pod Security `restricted` & non-root enforcement:** App namespaces enforce `pod-security.kubernetes.io/enforce: restricted` (`runAsNonRoot: true`, `allowPrivilegeEscalation: false`, `capabilities.drop: ["ALL"]`, `RuntimeDefault` seccomp, and `readOnlyRootFilesystem: true` on sandboxed apps). Exceptions are tightly scoped and tracked in [policy/pod-security-exceptions.yaml](policy/pod-security-exceptions.yaml) (verified by `scripts/check-pod-security.py` in CI).
3. **Zero-trust `NetworkPolicy` & SSRF protection:** Namespaces default-deny ingress and egress, whitelisting only required peers and ports. Pods allowed to reach internet `:443`/`:80` (`billing`, `litellm`, `karakeep`, `liana-web`, `product-research`) explicitly block RFC1918, CGNAT, link-local, and loopback CIDRs (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10`, `169.254.0.0/16`, `127.0.0.0/8`) so SSRF cannot pivot to the LAN, other pods, or the k3s apiserver.
4. **Split Certificate Authorities ([infrastructure/config/cluster-issuers.yaml](infrastructure/config/cluster-issuers.yaml)):** `home-arpa-ca-issuer` signs LAN browser TLS (`vault.home.arpa`, `liana.home.arpa`, `immich.home.arpa`), whereas `internal-services-ca-issuer` is isolated for service-to-service **mTLS** (`llm-gateway` ↔ `billing:8081`). Trusting the LAN CA on a device never grants mTLS access to internal APIs.
5. **Secrets, SOPS rotation & `never`-rotate keys:** Every Git secret is a single-document `*.sops.yaml` encrypted with `age`, checked by Gitleaks, and registered in [scripts/rotation.yaml](scripts/rotation.yaml) (enforced by CI). Stakater Reloader rolls pods when Secrets/ConfigMaps change. **Never rotate** `billing-account-pepper` (`ACCOUNT_PEPPER`) or `postmoogle-data-secret` (`generator: {type: never}`): rotating `ACCOUNT_PEPPER` permanently locks out every existing anonymous billing account number.
6. **Least-privilege external credentials & app guardrails:**
   - **BTCPay API key:** Grant only `btcpay.store.cancreateinvoice` and `btcpay.store.canviewinvoices` scoped to the billing store — never `canmodifyinvoices`, store settings, or payout permissions.
   - **Liana Web:** Uses a `sendrawtransaction`-only `bitcoind` RPC user (`liana-broadcast` via `rpcwhitelist`) and a GET-only `/node/rest/*` nginx allowlist; protect `liana.packetwraith.site` with Cloudflare Access.
   - **Karakeep:** Never uncomment `karakeep.packetwraith.site` until your admin account is created on `http://karakeep.home.arpa` and `DISABLE_SIGNUPS: "true"` is committed in the same change.
   - **Vikunja:** Never uncomment `vikunja.packetwraith.site` until your account is created on `http://vikunja.home.arpa` and `VIKUNJA_SERVICE_ENABLEREGISTRATION: "false"` is committed in the same change.
   - **llm-gateway:** Refuses plain HTTP to `billing:8081` and returns 404 for `/internal/*` on public hosts.
7. **Runtime detection & emergency stop:** Tetragon eBPF `TracingPolicy` events and Loki logs feed `sec-sentinel` ([apps/security](apps/security/kustomization.yaml)), which alerts Hermes and can quarantine workloads (drop-all `NetworkPolicy` + `kustomize.toolkit.fluxcd.io/reconcile=disabled`) or trigger `just emergency-stop` / `!emergency-stop` (suspends Flux and sets GitHub `EMERGENCY_FREEZE=true`).
