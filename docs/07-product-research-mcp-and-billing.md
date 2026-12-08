# 07 · Product research: MCP, LLM bridge & billing

`product-research` is an automated product-research web app, MCP server and billable
API backed by the local `llama-swap` on the LLM workstation. It is a single Rust binary
(Axum + Tokio + SQLite, UI embedded) that measured **~4 MB RSS** idle and under 5
concurrent runs. The pod limit is 60 Mi.

```
                    LAN                                    Internet (opt-in)
  browser ──► product-research.home.arpa ─┐        research.<zone> ─┐   llm.<zone> ─┐
  Hermes  ──► product-research.product-research.svc/mcp             │              │
                                          ▼                         ▼              ▼
                            ┌──────────────────────────┐   cloudflared → Traefik (edge)
                            │ product-research (serve) │◄──────────┘              │
                            │  /ui/*  private UI        │                          │
                            │  /api/v1/*  billable API  │      ┌───────────────────▼──┐
                            │  /mcp  MCP tools          │      │ ai-bridge/llm-gateway │
                            │  SQLite ledger on a PV    │      │  Bearer-auth proxy    │
                            └────────────┬─────────────┘      │  /internal/update-…   │
                    search: SearXNG / Brave / MCP              └──────────┬────────────┘
                    pay:    CLN / BTCPay / LNbits (+ Stripe, PayPay)      │ patches
                                         ▼                                ▼
                     llama-swap-upstream.ai-bridge.svc:8080  ──►  EndpointSlice ──► 192.168.8.176:8080
                     (selectorless Service, stable name)          (workstation, DHCP)   llama-swap
                                                                           ▲
                                     scripts/sync-llm-endpoint.sh ─────────┘ (HMAC heartbeat, every 15 s)
```

| What | Where |
|---|---|
| Source (Rust, UI in `static/`) | `services/product-research/` |
| App manifests | `apps/product-research/` (Flux Kustomization `product-research`) |
| LLM bridge manifests | `apps/ai-bridge/` (Flux Kustomization `ai-bridge`) |
| Flux wiring | `clusters/prod/product-research.yaml` (own health checks, `prune: true`) |
| Image build + digest pin | `.github/workflows/build-product-research.yaml` |
| Workstation heartbeat | `scripts/sync-llm-endpoint.sh` |
| Secrets | `apps/product-research/product-research-secrets.sops.yaml`, `apps/ai-bridge/llm-gateway-secrets.sops.yaml` (all registered in `scripts/rotation.yaml`) |

## First deployment (one time)

1. On the k3s node, create the ledger directory. The ledger holds paid customer
   balances, so it uses a `Retain` PV rather than an `emptyDir` (`/tmp` is still an `emptyDir`):
   ```bash
   sudo install -d -o 65532 -g 65532 -m 0750 /external/app-data/product-research
   ```
2. Merge to `main`. `build-product-research.yaml` runs the tests, builds the image, pushes
   it to GHCR and commits the `tag@digest` into both Deployments. Until that first build
   lands, the `product-research` and `ai-bridge` Kustomizations report `ImagePullBackOff`.
   They are separate Flux Kustomizations, so the rest of `apps` is unaffected.
3. `just health` turns green. Open `http://product-research.home.arpa/ui/`.

Defaults after the first deploy: UI on the LAN only (Basic auth), billing on with
`PAYMENT_BACKEND=none` (API callers need a key you create), no search backend
(reports say "no live sources"), and no public hostnames.

---

## 1. The private web UI and the MCP plugin

### Web UI

- URL: `http://product-research.home.arpa/ui/` (LAN ingress) or
  `kubectl -n product-research port-forward svc/product-research 8080:80`.
- Login: user `admin`, password from `just pr-secret UI_ADMIN_PASSWORD`.
- **Research** tab: query, category, criteria, model (dropdown filled from llama-swap
  `/v1/models`; `● loaded` marks models already in memory), depth. It shows live
  progress (plan → search → read → synthesize), then the comparison table, product cards,
  price tiers, caveats and sources. Export as `.md` or `.json`, or copy the Markdown.
  Runs from the UI are logged but not billed.
- **Compare** tab: 2–6 named products, side by side.
- **Billing** tab (`/ui/billing`): see [§ 3](#3-billing-lightning--bitcoin-first-fiat-later).

The UI runs the same pipeline (`research.rs`) as the API and the MCP tools.

**How the UI stays private.** A middleware in front of `/`, `/ui/*` and `/ui/api/*`:
- returns **404** for anything that came through Cloudflare (`CF-Connecting-IP`,
  `CF-Ray`, … headers, which cloudflared always adds) or that names a public hostname
  (`PUBLIC_HOST_SUFFIXES=packetwraith.site`), unless `ENABLE_PUBLIC_UI=true`;
- requires Basic auth whenever `UI_ADMIN_PASSWORD` is set (always for public access;
  the pod refuses to start with `ENABLE_PUBLIC_UI=true` and no password of ≥ 16 chars);
- refuses state-changing UI calls without `X-Requested-With: pr-ui` (CSRF);
- serves a strict CSP (no inline script). Report content is rendered with `textContent` only.

`/api/v1/*` and `/mcp` are not behind this middleware: they are the billable surface.

**Expose the UI publicly later (not recommended):** turn on the `research.<zone>` route
([§ 3](#make-the-api-public)), set `ENABLE_PUBLIC_UI: "true"` in
`apps/product-research/configmap.yaml`, and keep `UI_ADMIN_PASSWORD` strong. Putting
Cloudflare Access in front of it is better still.

### MCP server

Endpoint: `POST /mcp` (Streamable HTTP, protocol `2025-06-18`, also accepts
`2025-03-26` / `2024-11-05`). Send `Accept: application/json, text/event-stream`
to get SSE `notifications/progress` events (when you pass a `progressToken`) followed by the result.

| Tool | Billing | Does |
|---|---|---|
| `research_product(query, category?, criteria?, model?, depth?)` | metered | Full pipeline → Markdown + `structuredContent` JSON |
| `compare_products(items, criteria?, model?)` | metered | Side-by-side comparison of 2–6 products |
| `list_available_models()` | free | llama-swap models, loaded state, default |

`initialize`, `tools/list` and `ping` never need credentials. A metered `tools/call`
accepts any of:

| Credential | Header | Charged |
|---|---|---|
| Internal token (trusted cluster clients) | `Authorization: Bearer <MCP_INTERNAL_TOKENS>` | 0 (usage logged as `internal`) |
| Prepaid API key | `Authorization: Bearer pr_live_…` | actual usage |
| L402 | `Authorization: L402 <macaroon>:<preimage>` | the invoiced amount |
| none | — | **HTTP 402** with a Lightning invoice ([§ 3](#l402-pay-per-call)) |

#### Connect Hermes

Hermes calls the in-cluster Service with the unmetered internal token. NetworkPolicy
already allows `hermes-agent` → `product-research:8080`.

1. Store the same token for Hermes:
   ```bash
   # plaintext only on a pipe, never on disk
   TOKEN=$(just pr-secret MCP_INTERNAL_TOKENS)
   printf 'apiVersion: v1\nkind: Secret\nmetadata: {name: hermes-product-research, namespace: hermes-agent}\ntype: Opaque\nstringData: {PRODUCT_RESEARCH_TOKEN: "%s"}\n' "$TOKEN" \
     | sops encrypt --filename-override apps/hermes-agent/product-research-secret.sops.yaml \
         --input-type yaml --output-type yaml /dev/stdin > apps/hermes-agent/product-research-secret.sops.yaml
   ```
   Add the file to `apps/hermes-agent/kustomization.yaml`. In `scripts/rotation.yaml`,
   add it as a second target of `product-research-internal-token`
   (`key: PRODUCT_RESEARCH_TOKEN`) so both ends always rotate together.
2. In `apps/hermes-agent/helmrelease.yaml`:
   ```yaml
       config:
         mcp_servers:
           product-research:
             url: http://product-research.product-research.svc.cluster.local/mcp
             headers:
               Authorization: "Bearer ${PRODUCT_RESEARCH_TOKEN}"
             timeout: 600          # deep research on a small GPU takes minutes
             enabled: true
       configSecretEnv:
         - name: PRODUCT_RESEARCH_TOKEN
           secretName: hermes-product-research
           key: PRODUCT_RESEARCH_TOKEN
   ```
3. Ask Hermes: "research the best quiet mechanical keyboard under $150" or "compare the
   Kindle Paperwhite and the Kobo Clara BW".

#### Other MCP clients

```bash
# Claude Code (LAN)
claude mcp add --transport http product-research http://product-research.home.arpa/mcp \
  --header "Authorization: Bearer pr_live_..."

# Generic mcp.json
{"mcpServers": {"product-research": {"type": "http", "url": "https://research.packetwraith.site/mcp",
  "headers": {"Authorization": "Bearer pr_live_..."}}}}

# Smoke test with curl
curl -s http://product-research.home.arpa/mcp -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' | jq '.result.tools[].name'
```

Browser-origin requests whose `Origin` doesn't match `Host` are rejected (DNS-rebinding guard).

### Search backends

Set in `apps/product-research/configmap.yaml`. They are tried in `SEARCH_BACKENDS`
order; unconfigured or failing ones are skipped, and the report records which backend
served it and any errors.

| Backend | Configure | Notes |
|---|---|---|
| SearXNG | `SEARXNG_URL` | Enable `json` in `search.formats` of its `settings.yml`. If it runs in-cluster, uncomment its egress rule in `networkpolicy.yaml`. |
| Brave Search API | `just rotate-secret product-research-search-keys --manual` | `BRAVE_API_KEY` |
| Any MCP search server | `MCP_SEARCH_URL`, `MCP_SEARCH_TOOL`, `MCP_SEARCH_TOKEN` (secret) | Called with `{query, count, max_results}`; JSON or plain-text results accepted |

With `FETCH_PAGES=true` the top 2 (standard) or 5 (deep) results are fetched and reduced
to text (400 KB / 2,500 chars cap; private and internal hosts refused in code and by NetworkPolicy).

---

## 2. Workstation IP sync and switching LLMs

### How the route stays stable

`llama-swap-upstream.ai-bridge.svc.cluster.local:8080` is a **selectorless Service**.
Its EndpointSlice `llama-swap-upstream-workstation` holds the workstation address.
Cluster workloads (product-research, and Hermes if you point it there) and the optional
`llm.<zone>` route never see the raw IP.

Flux creates the slice once (`kustomize.toolkit.fluxcd.io/ssa: IfNotPresent`) and then
leaves the address alone. Three things keep it current:

1. **Heartbeat** (primary, seconds): `scripts/sync-llm-endpoint.sh` runs on the
   workstation every 15 s. If the IP changed, it POSTs an HMAC-signed
   `{"ip","port"}` to `llm-gateway` `/internal/update-upstream`. The gateway checks the
   signature, the ±60 s timestamp and replays, accepts only IPs in
   `ALLOWED_UPSTREAM_CIDRS` (192.168.8.0/24), probes `http://ip:port/v1/models` from
   inside the cluster, and then patches the EndpointSlice. Its RBAC allows only `get`/`patch`
   on that single object. `/internal/*` returns 404 through the tunnel.
2. **LAN probe** (fallback): every 20 s the gateway probes the current endpoint. After
   3 failures it tries `PROBE_HOSTNAMES` (router DNS; GL.iNet and dnsmasq publish DHCP
   hostnames as `<host>.lan`), then, if `PROBE_SUBNET_SCAN=true`, scans the allowed /24
   for a llama-swap on :8080.
3. **Manual**: `just llm-upstream` shows the target; `just llm-upstream-set 192.168.8.200` repoints it.

The best fix is still a DHCP reservation for the workstation on the router. The
heartbeat covers the cases where that isn't possible.

### Install the heartbeat on the workstation (192.168.8.176)

```bash
# on your laptop / wherever the age key is: copy the HMAC key over SSH
sops decrypt --extract '["stringData"]["UPSTREAM_SYNC_TOKEN"]' apps/ai-bridge/llm-gateway-secrets.sops.yaml \
  | ssh workstation 'umask 077; mkdir -p ~/.config/llm-sync && cat > ~/.config/llm-sync/token'

# on the workstation (needs curl, iproute2, and openssl or python3)
scripts/sync-llm-endpoint.sh --install        # systemd user timer, every 15 s, survives logout
journalctl --user -u llm-sync -f              # "publishing 192.168.8.176:8080 ..."
```

Optional `~/.config/llm-sync/env`:
```bash
LLAMA_SWAP_PORT=8080                # what llama-swap listens on
LLM_SYNC_HOST=llm-bridge.home.arpa  # LAN ingress of llm-gateway (AdGuard *.home.arpa rewrite)
K3S_NODE=k3s.local                  # mDNS name of the k3s node (Avahi) if *.home.arpa doesn't resolve
K3S_NODE_IP=192.168.8.189           # last resort
LLM_SYNC_IFACE=enp5s0               # pin the interface if the box has several
```

The script publishes only while the local llama-swap answers `/v1/models`. It re-pushes
an unchanged address every 5 minutes to repair drift. `--force` pushes now, and
`LLM_SYNC_MODE=kubectl` patches the slice directly with your kubeconfig instead of the webhook.

`llama-swap` must listen on the LAN (`--listen 0.0.0.0:8080`), not on `127.0.0.1`.

### Switch or add LLMs

- **Add or replace a model:** edit `config.yaml` of llama-swap on the workstation
  (`models:` → `cmd: llama-server --model … --port ${PORT}`) and restart llama-swap. It
  appears in the UI dropdown, in `GET /api/v1/models` and in `list_available_models` immediately.
- **Default model:** `DEFAULT_LLM_MODEL` in `apps/product-research/configmap.yaml`
  (the llama-swap model key). Empty means the first listed model.
- **Per request:** `model` in the UI, the REST body or MCP tool arguments.
- The research pipeline asks for `response_format: json_object` and repairs non-JSON
  output once. Instruction-tuned models of 7–8B parameters and up (Qwen3, Gemma 3,
  Llama 3.x) give much better comparisons than 2–3B ones.
- Use the in-cluster `llama-swap` (`apps/llama-swap`) instead: set
  `LLM_BASE_URL: http://llama-swap.ai.svc.cluster.local:9931` and add an egress rule to the `ai` namespace.

### `llm.<zone>`: authenticated public access to llama-swap

1. In `apps/cloudflare/helmrelease.yaml`, uncomment the `llm.packetwraith.site` route
   (cloudflared → Traefik → `llm-gateway` → `llama-swap-upstream`).
2. Hand out the key: `just pr-secret LLM_PROXY_API_KEY`.
3. Any OpenAI client works:
   ```bash
   curl https://llm.packetwraith.site/v1/chat/completions -H "Authorization: Bearer $KEY" \
     -H 'Content-Type: application/json' -d '{"model":"qwen3-8b","messages":[{"role":"user","content":"hi"}]}'
   ```
   Only `/v1/*` is proxied. Requests without the key get 401. The client's
   `Authorization`, cookies and `CF-*` headers are stripped before llama-swap, and
   token streams pass straight through.

> ⚠️ The existing `llama.packetwraith.site` route exposes the in-cluster `llama-swap`
> (`ai` namespace) **without authentication**. Consider removing it once
> `llm.<zone>` is in use.

Rotate the key with `just rotate-secret llm-proxy-api-key`; clients must be updated.

---

## 3. Billing: Lightning / Bitcoin first, fiat later

### Model

- **Credits** are integers; `MSAT_PER_CREDIT=1000` makes 1 credit = 1 sat.
- **Pricing** per endpoint (editable in `/ui/billing`): `base + per_1k_tokens × tokens/1000`,
  capped at `max`. Defaults: research 50 + 5/1k (max 500), compare 30 + 5/1k (max 400),
  models free. `GET /api/v1/estimate?endpoint=research&depth=deep` shows the cap.
- **Double-entry ledger** (SQLite). Every journal entry sums to zero, and `/readyz` fails
  if the trial balance isn't 0:

  | Event | Debit | Credit |
  |---|---|---|
  | top-up settled | `asset:lightning` / `asset:bitcoin` / `asset:stripe` / `asset:paypay` | `liability:key:<id>` |
  | request starts (hold the cap) | `liability:key:<id>` | `liability:holds` |
  | request ends | `liability:holds` | `revenue:usage` (actual) + `liability:key:<id>` (refund) |
  | L402 call | `asset:lightning` | `revenue:l402` |
  | admin grant | `expense:grants` | `liability:key:<id>` |

  A failed research run refunds the hold. A failed L402 call gives the token back for a retry.
- **Payment intents** are provider-agnostic: `provider` (`lightning|bitcoin|stripe|paypay`),
  `backend`, idempotent `UNIQUE(backend, external_tx_id)`, `amount_minor`, `currency`,
  `credits_granted`, `status`. Settlement flips `pending → settled` and posts the ledger
  entry in one transaction, so webhooks and polling can race safely. Webhook deliveries
  are de-duplicated on `(provider, event_id)`.
- Responses carry `X-Credits-Charged`, `X-Credits-Remaining` and `X-Request-Id`.

### L402 pay-per-call

```bash
$ curl -i -X POST https://research.packetwraith.site/api/v1/research \
    -H 'Content-Type: application/json' -d '{"query":"best e-reader","depth":"quick"}'
HTTP/1.1 402 Payment Required
WWW-Authenticate: L402 macaroon="AgEQcHJv…", invoice="lnbc800n1…"
WWW-Authenticate: LSAT macaroon="AgEQcHJv…", invoice="lnbc800n1…"
{"error":"payment required","credits":80,"amount_sat":80,"invoice":"lnbc800n1…","macaroon":"AgEQ…",…}

# pay the invoice with any wallet, take the preimage, retry:
$ curl -X POST … -H "Authorization: L402 AgEQcHJv…:<preimage-hex>" -d '{"query":"best e-reader","depth":"quick"}'
HTTP/1.1 200 OK
X-Credits-Charged: 80
```

The macaroon is a standard v2 macaroon (go-macaroon/Aperture identifier layout:
version, payment hash, token id) with caveats `services=product-research:0`,
`product-research_capabilities=<endpoint>` and `product-research_valid_until=<unix>`
(24 h). The retry needs no node call: `sha256(preimage) == payment_hash` proves payment.
Tokens are single-use. A token paid for a cheaper call is refused for a pricier one,
without being consumed.

### Prepaid keys (zero signup)

```bash
# create a key (rate-limited, 0 credits) + a Lightning invoice for 5,000 credits
curl -s -X POST https://research.packetwraith.site/api/v1/billing/keys \
  -H 'Content-Type: application/json' -d '{"label":"my-app","topup_credits":5000,"method":"lightning"}'
# → {"api_key":"pr_live_…","topup":{"id":"pi_…","payment_request":"lnbc50u1…",…}}

curl -s https://research.packetwraith.site/api/v1/billing/payments/pi_…     # status (settles on payment)
curl -s -X POST …/api/v1/billing/topup -H "Authorization: Bearer pr_live_…" -d '{"method":"onchain","amount":20000}'
curl -s …/api/v1/account -H "Authorization: Bearer pr_live_…"                # balance
```

`method`: `lightning`, `onchain` (CLN fresh address or BTCPay invoice), `stripe`, `paypay`.
In `/ui/billing` you can also create keys with free credits, grant credits, revoke keys,
issue top-up invoices, inspect payments and usage, and edit prices.

### Choose a crypto backend (`PAYMENT_BACKEND`)

Set the non-secret part in `apps/product-research/configmap.yaml` and the credential
with `just rotate-secret <group> --manual` (SOPS-encrypted, Reloader restarts the pod).

**Core Lightning (CLN REST)**, the in-cluster `apps/cln` (currently commented out in `apps/kustomization.yaml`):
```bash
# least-privilege rune: receive only
lightning-cli createrune restrictions='[["method=invoice","method=listinvoices","method=newaddr","method=listfunds"]]'
just rotate-secret product-research-cln-rune --manual          # paste the rune
just rotate-secret product-research-cln-ca --manual            # clnrest's CA PEM (self-signed TLS)
```
```yaml
  PAYMENT_BACKEND: cln
  CLN_REST_URL: https://<cln-service>.cln.svc.cluster.local:3010
```
Egress to namespace `cln` on port 3010 is already allowed. CLN has no webhook here:
pending invoices are polled every 15 s.

**BTCPay Server (Greenfield)**: one invoice offers Lightning and on-chain.
```yaml
  PAYMENT_BACKEND: btcpay
  BTCPAY_URL: https://btcpay.example.com
  BTCPAY_STORE_ID: <store id>
```
API key permissions: `btcpay.store.cancreateinvoice` and `btcpay.store.canviewinvoices`
(`just rotate-secret product-research-btcpay-key --manual`). Then add a store webhook
pointing at `https://research.<zone>/api/v1/billing/webhooks/btcpay` for the events
*Invoice settled*, *expired* and *invalid*, using the secret from
`just pr-secret BTCPAY_WEBHOOK_SECRET` (generate one first with
`just rotate-secret product-research-btcpay-webhook`). Polling still covers missed deliveries.

**LNbits**: use the wallet's **invoice/read key**, never the admin key.
```yaml
  PAYMENT_BACKEND: lnbits
  LNBITS_URL: https://lnbits.example.com
```
`just rotate-secret product-research-lnbits-key --manual`.

External BTCPay or LNbits instances are reached over the public-443 egress rule. For an
in-cluster or LAN instance, add a narrow egress rule to `networkpolicy.yaml`.

**Test without real sats:** `PAYMENT_BACKEND=fake` issues `lnfake…` invoices. In
`/ui/billing` → *Test L402*, **Simulate payment** reveals the preimage and fills in the
retry `curl`. Never combine `fake` with a public route.

### Make the API public

Once a backend is configured, uncomment the `research.packetwraith.site` block at the
end of `apps/cloudflare/helmrelease.yaml`. That single entry creates the tunnel rule
and the DNS record. API and MCP are reachable; the UI keeps returning 404 for tunnel
traffic. Remove the entry to unpublish (external-dns deletes the record).

### Add Stripe (cards) later

1. Stripe dashboard: create a restricted key (Checkout Sessions: write) and a webhook
   endpoint `https://research.<zone>/api/v1/billing/webhooks/stripe` with the events
   `checkout.session.completed`, `checkout.session.async_payment_succeeded`,
   `checkout.session.async_payment_failed` and `checkout.session.expired`.
2. `just rotate-secret product-research-stripe --manual`, then `just rotate-secret product-research-stripe-webhook --manual` (`whsec_…`).
3. ConfigMap: `ENABLE_STRIPE: "true"`, `STRIPE_CURRENCY`, `STRIPE_CREDITS_PER_MINOR`
   (default 10 credits per cent). `STRIPE_PAYMENT_METHODS` (default `card`) can include
   other methods Stripe enables for your account, e.g. `card,paypay` where offered.
4. `POST /api/v1/billing/topup {"method":"stripe","amount":500}` (amount in minor units,
   here $5.00) returns a `checkout_url`.

Signatures are verified (`Stripe-Signature`, 5-minute tolerance) and credits are granted
once per session id.

### Add PayPay (OPA) later

1. PayPay for Developers: get the API key, secret and merchant id (use the sandbox first).
2. `just rotate-secret product-research-paypay --manual`, then `just rotate-secret product-research-paypay-secret --manual`.
3. ConfigMap: `ENABLE_PAYPAY: "true"`, `PAYPAY_MERCHANT_ID`, `PAYPAY_CREDITS_PER_JPY`,
   and `PAYPAY_BASE_URL: https://api.paypay.ne.jp` for production.
4. Register the notification URL `https://research.<zone>/api/v1/billing/webhooks/paypay`.
   PayPay notifications are unsigned, so they are only a hint: the payment state is always
   re-read from the HMAC-authenticated OPA API before crediting.
5. `POST /api/v1/billing/topup {"method":"paypay","amount":1000}` (yen) returns the PayPay QR/checkout `checkout_url`.

Adding a provider means one adapter file in `services/product-research/src/billing/`
implementing `BillingProvider` (`create_invoice` / `create_onchain` / `create_checkout`,
`status`, `parse_webhook`). The schema, ledger and API stay as they are.

### Secrets and rotation

| Group | `just rotate-secrets` | Notes |
|---|---|---|
| `product-research-ui-password` | ✅ auto | UI / billing admin password |
| `product-research-l402-root-key` | manual | invalidates outstanding (even paid) L402 tokens |
| `product-research-internal-token` | manual | add Hermes' copy as a second target when wired |
| `product-research-{cln-rune,cln-ca,btcpay-key,btcpay-webhook,lnbits-key}` | manual | node / server credentials |
| `product-research-{stripe,stripe-webhook,paypay,paypay-secret}` | manual | fiat |
| `product-research-{search-keys,mcp-search-token,llm-api-key}` | manual | search / LLM |
| `llm-proxy-api-key` | manual | external clients hold a copy |
| `llm-upstream-sync-token` | manual | then re-copy to the workstation ([§ 2](#install-the-heartbeat-on-the-workstation-1921688176)) |
| `llm-upstream-api-key` | manual | only if llama-swap requires a key |

Values still set to `REPLACE_ME` are treated as unset.

---

## Security model

| Control | product-research | llm-gateway |
|---|---|---|
| Pod | non-root 65532, read-only rootfs, no caps, no privilege escalation, RuntimeDefault seccomp, PSS `restricted` namespace | same |
| SA token | not mounted | mounted; Role = `get`/`patch` on one EndpointSlice |
| Ingress | Traefik, tunnel connectors, Hermes, Prometheus on :8080 | Traefik, tunnel connectors, Prometheus on :8080 |
| Egress | DNS, workstation /24:8080, `cln`:3010, public internet 80/443 (no private ranges) | DNS, workstation /24:8080, API server |
| Telemetry | Tetragon connect/file policy + exec export (`sandbox.homelab.dev/quick-app`) → sec-sentinel | exec export |

NetworkPolicy cannot match hostnames, so "search APIs and payment backends" means public
:443. The egress to `llama-swap-upstream` is expressed as the workstation /24 on :8080,
because policies see the post-DNAT pod-to-endpoint address. Keep that range equal to
`ALLOWED_UPSTREAM_CIDRS`.

## Troubleshooting

| Symptom | Check |
|---|---|
| UI says `LLM: llama-swap unreachable` | `just llm-upstream`; on the workstation `curl localhost:8080/v1/models`; `journalctl --user -u llm-sync`; `kubectl -n ai-bridge logs deploy/llm-gateway` |
| Heartbeat returns 422 | the gateway couldn't reach `ip:port/v1/models`: llama-swap bound to 127.0.0.1, or the workstation firewall blocks 8080 from the node |
| Heartbeat returns 401 | token mismatch or clock skew > 60 s (check NTP on both machines) |
| Reports say "without live web sources" | no search backend configured / all failing (`meta.search_errors` in the JSON export) |
| Pod not Ready | `/readyz` reports `ledger out of balance` or `database unavailable`; check the PV directory ownership (65532) |
| 402 with no invoice | `PAYMENT_BACKEND=none`: create a key in `/ui/billing` or configure a backend |
| `/ui/` 404 from the internet | expected (private by default) |
