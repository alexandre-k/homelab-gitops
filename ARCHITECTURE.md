# Architecture

Single-node k3s homelab, fully reconciled from this repository by Flux.
Day-to-day procedures: [OPERATIONS.md](OPERATIONS.md). Current state: [STATUS.md](STATUS.md).

## Reconciliation layers

```
flux-system (GitRepository main, 1 min)
 ├─ infrastructure          controllers + CRDs: cert-manager, CNPG, external-dns, Reloader, Tetragon, Traefik config
 │   └─ infrastructure-config   ClusterIssuers (needs layer-1 CRDs)
 │       ├─ apps                 ./apps (apps/kustomization.yaml), wait: true, prune: true
 │       ├─ ai-bridge            ./apps/ai-bridge        own health check (llm-gateway)
 │       ├─ product-research     ./apps/product-research own health check
 │       └─ tailscale            ./infrastructure/tailscale  Tailscale operator (needs hand-made OAuth Secret)
 │           └─ tailnet          ./apps/tailnet          bitcoind + Fulcrum on the tailnet (also after apps)
```

Everything is `prune: true`: deleting a manifest deletes the object. Workloads with
self-built images that may not exist yet (`product-research`, `ai-bridge`) get their
own Flux Kustomization, so a failed rollout cannot block the shared `apps` layer.

## Ingress

| Path | How | Declared in |
|---|---|---|
| LAN | Traefik (k3s) on the node IP, `*.home.arpa` wildcard in AdGuard | `apps/*/ingress-lan.yaml` |
| Internet | `cloudflared` tunnel → Service, or → Traefik when `edge: true` (access logs feed sec-sentinel) | **only** `apps/cloudflare/helmrelease.yaml` `values.routes` (DNS records follow via external-dns) |

Nothing is public unless it is listed in that one route list. Opt-in entries for
`research.<zone>` and `llm.<zone>` are kept there commented out.

## Secrets

SOPS + age (`.sops.yaml`). Flux decrypts with the `sops-age` Secret. Every key of every
`*.sops.yaml` is registered in `scripts/rotation.yaml` (CI enforces it).
`just rotate-secrets` rotates the `auto` groups, commits, pushes and waits for Reloader
rollouts; `just rotate-secret <group>` handles the rest.

## Security baseline

- **quick-app-sandbox** (`templates/quick-app-sandbox`): non-root, read-only rootfs,
  `capabilities.drop: [ALL]`, no privilege escalation, no SA token, RuntimeDefault
  seccomp, PSS `restricted` namespace, default-deny NetworkPolicy with explicit allows,
  and a Tetragon TracingPolicy for connect/file telemetry.
- **sec-sentinel** (`apps/security`, `services/sec-sentinel`): Loki + Tetragon detections,
  alerts to Hermes, MCP triage tools, quarantine and emergency stop.
- CI: manifest validation, gitleaks, Trivy guardrail for quick apps, Renovate config validation.

## AI stack

```
                   ┌───────────── k3s node (192.168.8.189) ─────────────┐
 LAN / Hermes ───► │ product-research  (Rust, ~4 MB RSS)                 │
 tunnel (opt-in) ─►│   /ui (LAN only) · /api/v1 + /mcp (billable)        │
                   │   SQLite ledger (app-data PVC) · search connectors      │
                   │        │                                            │
                   │        ▼                                            │
                   │ llama-swap-upstream.ai-bridge (selectorless Service) │
                   │        │ EndpointSlice, repointed by llm-gateway    │
                   └────────┼────────────────────────────────────────────┘
                            ▼
              LLM workstation 192.168.8.176 (DHCP) : llama-swap → llama-server
              scripts/sync-llm-endpoint.sh heartbeat → llm-gateway /internal/update-upstream
```

- **product-research** (`services/product-research`, `apps/product-research`): one
  research pipeline (plan → search → read → synthesize) shared by the web UI, the REST
  API and the MCP tools `research_product`, `compare_products` and
  `list_available_models`. It is billed through a `BillingProvider` trait and a
  double-entry SQLite ledger. L402 and prepaid keys work today via CLN, BTCPay or LNbits;
  Stripe and PayPay adapters sit behind flags.
- **ai-bridge** (`apps/ai-bridge`): the stable name for the workstation's llama-swap,
  plus `llm-gateway` (same image, `gateway` mode). It runs the Bearer-authenticated
  proxy for `llm.<zone>`, the signed heartbeat webhook and the LAN probe fallback.
- **llama-swap** (`apps/llama-swap`): an optional in-cluster instance (`ai` namespace) for small models.
- **Hermes** (`apps/hermes-agent`): the chat agent; it consumes MCP servers (sec-sentinel, product-research).

Details: [docs/07-product-research-mcp-and-billing.md](docs/07-product-research-mcp-and-billing.md).
