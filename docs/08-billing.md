# 08 · Billing: one prepaid wallet for every service

`billing` is a small Rust service (Axum + PostgreSQL, 64 Mi memory limit) that gives every
customer one prepaid balance usable across all homelab services: the LLM API today,
game extras, a VPN or anything else later. It is modelled on Mullvad / IVPN accounts:
**a random account number is the whole login**. No email, no password, no name.

```
 customer ──► account.<zone> ──► billing :8080 (portal, account API) ──► btcpay.<zone> (checkout only)
                                     │                                  (BTC-LN / BTC / Polygon USDT)
 OpenAI client ─► llm.<zone> ─► llm-gateway ──authorize/capture──► billing :8081 (service API)
                                     │
                                     └──► litellm (ai :4000) ──► llama-swap (workstation) / OpenRouter
 game / VPN / … ──────────────────────────authorize/charge────────► billing :8081
```

| What | Where |
|---|---|
| Source | `services/billing/` (portal in `static/`) |
| Manifests | `apps/billing/`, Flux Kustomization `billing` in `clusters/prod/billing.yaml` |
| BTCPay + NBXplorer | `apps/btcpay/` (CNPG `btcpay`/`nbxplorer` DBs, `bitcoind` RPC, pay-only `btcpay.<zone>`, LAN `btcpay.home.arpa`) |
| Database + role | `apps/postgresql/` (`billing`, `btcpay`, `nbxplorer` roles and Databases on the shared CNPG cluster) |
| Internal TLS | `internal-services-ca-issuer` in `infrastructure/config/cluster-issuers.yaml`, `apps/billing/certificate.yaml`, `apps/ai-bridge/billing-client-certificate.yaml` |
| LLM metering | `services/product-research/src/metering.rs` (runs as `ai-bridge/llm-gateway`) |
| Image build + digest pin | `.github/workflows/build-billing.yaml` |
| Secrets | `apps/billing/billing-secrets.sops.yaml`, `apps/postgresql/billing-db-role.sops.yaml`, `apps/ai-bridge/llm-gateway-billing.sops.yaml` (all in `scripts/rotation.yaml`) |

## Design

### Accounts and credentials

| Credential | Looks like | Stored as | Can do |
|---|---|---|---|
| Account number | `4821 0937 5512 7730` (16 random digits, ~53 bits) | Argon2id(digits, secret `ACCOUNT_PEPPER`) | sign in to the portal, top up, create keys, pay for any service |
| API key | `bk_` + 64 hex | SHA-256 | pay for the services it is scoped to (none = all). Cannot manage the account |
| Portal session | HttpOnly, SameSite=Strict cookie, HMAC-signed, 7 days | not stored | same as the account number, in the browser |
| Service token | `SERVICE_TOKEN_<NAME>` env | Kubernetes secret | call the internal API as service `<name>` |

- The number is shown once, at creation. Losing it means losing the balance: that is
  the price of keeping nothing that could identify or recover anyone. The portal makes
  the customer tick "I have saved my account number" before continuing.
- A dump of the database alone cannot be used to sign in: the pepper lives in a
  separate secret. Even with both, trying all 10^16 numbers means 10^16 memory-hard
  Argon2id hashes (8 MiB, 3 passes each). Lookups stay fast because a verified number is
  cached in memory for 10 minutes (keyed by an HMAC, never stored). Online guessing is
  rate-limited (20 sign-in attempts per 10 min per client, in memory).
- Apps such as a VPN client or a game can take the account number directly (like the
  Mullvad app). Programs (AI clients, scripts) should use a scoped API key instead.
- A key can carry a spending limit (`limit_micros`, none = no limit). Open holds and
  what the key already spent count against it, so a key limited to 0 can only use free
  models. Connecting a registered site (`?connect=<id>`) asks the visitor for that
  limit (Free only, $1, $5, No limit) and replaces the account's earlier key for the
  same site, since a key is shown only once.

### The account page (PacketWraith Account)

`account.<zone>` (old address `pay.<zone>`, see below) serves one static page (`static/index.html`, `app.js`, `app.css`, no
third-party requests, strict CSP) at `/` and `/topup`, built from the Stitch
"PacketWraith Console" design:

| Screen | Shows | API |
|---|---|---|
| Sign in / Create an account | 16-digit account number, or GitHub / Google through TinyAuth; optional "Remember on this device" (localStorage, off by default) | `POST /api/v1/login`, `POST /api/v1/accounts` |
| Home | balance, spending today / 7 / 30 days, services, recently connected apps | `GET /api/v1/me`, `GET /api/v1/usage` |
| Services | the `SERVICES_JSON` catalog (ConfigMap) | `GET /api/v1/config` |
| Add credit | presets, custom amount, BTCPay checkout | `POST /api/v1/topups` |
| Usage | daily chart and hourly charges, filter by service and by app or key | `GET /api/v1/usage?days=30` |
| Connected apps | **Apps** tab: keys a site got through Connect, badged `OAuth` with the app name and the site it was handed to; **Advanced** tab: keys made by hand (create with name, services, limit, last day) | `GET /api/v1/me`, `POST/PATCH/DELETE /api/v1/keys` |
| App or key detail | spend per day and per service, rename, limit, last day, remove | `PATCH /api/v1/keys/{id}` |
| Payments, Settings | last 30 days of top-ups; sign out, delete account | `DELETE /api/v1/me` |

How a key was made is stored on the key: `api_keys.app` (the registered app that got it
through Connect, NULL = made by hand) and `app_origin` (the exact site origin it was
handed to). Keys made by Connect before these columns existed carried the app id as
their label and are marked at start-up. `last_used_on` (a day, like
`accounts.active_on`) and `expires_on` (the key stops working after that day) are new
too. Ledger entries carry the spending `key_id`, so usage can be shown per connected
app; it disappears with the rest of the per-entry detail after `LEDGER_DETAIL_DAYS`.

Connect (`/?connect=<app>&origin=<site>&services=a,b`): the site opens it in a popup;
on Allow the page posts `{type: "billing:connected", app, api_key, balance_micros}` to
the registered origin and closes after 3 seconds ("Go back now" closes at once). A site
that cannot use a popup can pass `return=<url>` (one of its `allowed_return_prefixes`,
on the same origin): the browser goes back to `<url>#billing_key=bk_…&app=<id>`, and the
site should read the key and remove the fragment with `history.replaceState`. When the
balance is under $1 the screen offers an inline top-up in a new tab; free models work
without credit. The page moved from `pay.<zone>` to `account.<zone>`. `LEGACY_HOSTS` keeps the old
host answering: a plain page load there gets a 308 to `PUBLIC_URL` (same path and
query), while the API, the BTCPay webhook and `?connect=` popups are served as before,
because an opener checks the origin of the key message. Sessions do not carry over
(the cookie is per host), so customers sign in once more. Remove the `pay` route and
`LEGACY_HOSTS` once no site or webhook uses the old address.

Sign-in offers the account number and, when `OAUTH_ENABLED=true`, "Continue with
GitHub" and "Continue with Google" (TinyAuth ForwardAuth on `/api/v1/login/oauth`).
They come back to the same screen, including a Connect popup; a sign-in that does not
finish comes back with `?signin=failed`, and the page says so.

### Money: a USD ledger in micro-dollars

- All balances are integers in **micro-USD** (1 USD = 1,000,000), so per-token LLM prices
  need no rounding tricks. The portal shows dollars; payment providers convert from the
  coin the customer pays with at checkout, so the ledger carries no exchange-rate risk
  and holds no rate logic.
- Double-entry: every entry's postings sum to zero, and `/readyz` fails if all balances
  do not sum to zero. A CHECK constraint keeps each `wallet:<account>` at or above zero, so
  overspending is impossible even when requests race (tested with 20 concurrent holds).

| Event | Postings |
|---|---|
| top-up settled | `asset:<provider>` −x, `wallet` +x |
| hold (request starts) | `wallet` −x, `holds` +x |
| capture (request ends) | `holds` −x, `revenue:<service>` +used, `wallet` +(x − used) |
| one-shot charge | `wallet` −x, `revenue:<service>` +x |
| manual grant | `expense:grants` −x, `wallet` +x |
| account deleted | `wallet` −w, `holds` −h, `revenue:forfeited` +(w + h) |

Holds a service never settles (crash, timeout) are released after `HOLD_TTL_SECS` (15 min).

### What is stored, and for how long

| Data | Kept | Why |
|---|---|---|
| Account: id, Argon2id hash of the number, creation **day**, last-active **day** | until deleted; empty + idle for `INACTIVE_PURGE_DAYS` (365) → deleted | log in, purge idle accounts |
| API keys: SHA-256, label, scopes, creation day | until revoked | authenticate programs |
| Balance | while the account exists | it is the customer's money |
| Ledger entries (hour-rounded time, service, amounts) | `LEDGER_DETAIL_DAYS` (90), then folded into one "compacted" entry per run | refunds/debugging; afterwards only balances remain |
| Payments (amount, provider invoice id, status) | `PAYMENT_RETENTION_DAYS` (30) after creation | show "payment received", reconcile with BTCPay |
| Webhook delivery ids | 7 days | de-duplication |
| IP addresses, user agents, emails, names | **never** | client IPs are used only as in-memory rate-limit keys for one window |

- BTCPay receives only our random payment id (`orderId`) and the USD amount; buyer
  email collection is switched off per invoice. BTCPay keeps its own invoice records:
  archive old invoices there too if you want the same retention.
- The customer can delete the account from the portal at any time (remaining credit is
  forfeited, since there is nobody to pay it back to).
- Logs: the service logs no request lines, no account ids and no IPs. Traefik's edge
  access logs (for sec-sentinel) do contain client IPs; they never contain account
  numbers because those travel in bodies and cookies, not URLs.

What a breach would expose: hashes, balances, and roughly which service an anonymous
account id used in the last 90 days. No identity, nothing to log in with on its own.

### Payments

1. Portal: the customer taps **$5 / $10 / $20** (or types an amount).
2. billing creates a USD invoice at the provider and redirects to its hosted checkout.
3. The customer scans the QR code with any wallet: Lightning, on-chain BTC, and
   stablecoins (USDT/USDC) when the BTCPay plugin for them is enabled on the store.
4. BTCPay's webhook (verified with `BTCPay-Sig`) wakes billing, which **re-reads the
   invoice from the BTCPay API** before crediting; a 30 s poller covers missed webhooks.
   Settlement is idempotent (`UNIQUE(provider, external_id)` + a status flip in the same
   transaction as the ledger entry).
   Late payments: if the money arrives after the invoice expired (BTCPay flags it
   *Paid late*), billing still credits it, but only once every payment on the invoice
   is settled (confirmed). Recently expired invoices are re-checked every 5 minutes for
   48 hours, and a payment that is confirming (*Processing*) is never given up on.
   A partial payment (*Paid partial*) is not credited automatically: refund it in
   BTCPay or credit it by hand with `billing grant`.
5. BTCPay redirects back to the portal, which shows "Payment received".

**Cards later, with minimal admin:** add a provider variant (`services/billing/src/pay/`,
three calls: `create`, `status`, `verify_webhook`). The ledger, portal and service API
do not change. Two options:

- **Merchant of record** (Paddle, Lemon Squeezy, Polar…): they handle card data, VAT/sales
  tax, invoices and chargebacks; you only receive payouts. Least work for you, and they
  may require a customer email at checkout (stored on their side, never ours).
- **Stripe Checkout** as a pure funding source (`product-research` already has an adapter
  to port): cheaper, but tax handling and disputes are yours.

### How a service integrates

Internal API on `https://billing.billing.svc.cluster.local:8081`, `Authorization: Bearer $SERVICE_TOKEN_<NAME>`,
over **mutual TLS**: billing's certificate and every caller's client certificate come from
the private `internal-services-ca-issuer` ClusterIssuer (cert-manager, ECDSA P-256, 90 days,
renewed automatically; Reloader restarts pods on renewal). TLS is rustls with the `ring`
provider inside both binaries: no sidecar or mesh, so no extra memory per pod.
The `credential` is whatever the customer gave the service: an API key or an account number.

| Call | Body | Use |
|---|---|---|
| `POST /v1/verify` | `{credential}` | "is this a valid customer?" (VPN login, free endpoints); returns the balance |
| `POST /v1/authorize` | `{credential, amount_micros}` | reserve the maximum a metered request can cost → `hold_id` |
| `POST /v1/holds/{id}/capture` | `{amount_micros}` | charge the real cost (capped at the hold), refund the rest |
| `POST /v1/holds/{id}/release` | — | charge nothing |
| `POST /v1/charge` | `{credential, amount_micros}` | one-shot purchase (a game extra, a day of VPN) |

Errors: 401 unknown credential, 403 key not scoped for this service, 402
`{balance_micros, topup_url}` not enough credit, 402 `{reason: "key_limit",
limit_micros, spent_micros, topup_url}` the key's own spending limit is reached.

To add a service `game`:
1. Add `SERVICE_TOKEN_GAME` to `apps/billing/billing-secrets.sops.yaml` (`sops apps/billing/billing-secrets.sops.yaml`)
   and the same value to the game's secret; register both as one group in `scripts/rotation.yaml`.
2. Allow the game's namespace to reach `billing:8081` in `apps/billing/networkpolicy.yaml`
   (and egress from the game's namespace).
3. Give the game a client certificate: copy `apps/ai-bridge/billing-client-certificate.yaml`
   into its namespace, mount the Secret, and trust its `ca.crt` for billing.
4. Call `authorize`/`capture` (metered) or `charge` (fixed price) from the game.

Subscriptions such as "VPN for 30 days" fit the same API: the VPN calls `charge` once a
day (or per period) and disconnects on 402. A first-class "pass" (prepaid time
entitlement) is a natural next addition if it is needed.

### llama-swap behind billing

- `llama.packetwraith.site` (llama-swap with no authentication) is **removed**.
  `apps/llama-swap/networkpolicy.yaml` now admits only `llm-gateway`, so re-adding a
  route cannot silently reopen it.
- `llm.packetwraith.site` → `llm-gateway` is the public way in. Any OpenAI client works:
  ```bash
  curl https://llm.packetwraith.site/v1/chat/completions -H "Authorization: Bearer bk_…" \
    -H 'Content-Type: application/json' -d '{"model":"qwen3-8b","messages":[{"role":"user","content":"hi"}]}'
  ```
- Per request the gateway: (1) clamps `max_tokens` to `LLM_MAX_OUTPUT_TOKENS` and forces
  `n=1`, (2) holds `price(model, prompt estimate, max_tokens)`, (3) proxies to llama-swap
  with `stream_options.include_usage`, (4) captures the cost from llama-server's `usage`
  (streaming: from the last chunk; if the client hangs up mid-stream, the tokens produced
  so far). Upstream errors release the hold.
- `trailgraph.packetwraith.site` (apps/trailgraph, public web version) reaches the gateway
  in-cluster: its VLM proxy forwards the visitor's own API key or account number (typed in
  TrailGraph's Transpose → VLM API key), so map scans are charged like any other call.
- Only `/v1/models` (free, needs a valid key), `/v1/chat/completions`, `/v1/completions`
  and `/v1/embeddings` are served to customers. A request whose price is 0 (a free model
  and no request fee) only checks the key with `/v1/verify`: it takes no hold, so it works
  at a $0 balance and with keys limited to free models. The owner key `LLM_PROXY_API_KEY` stays
  unmetered and can reach every `/v1` path.
- Prices: `LLM_PRICES` in `apps/ai-bridge/gateway.yaml`, USD per million input/output
  tokens, per llama-swap model key: `default=0.20/0.60,qwen3-8b=0.10/0.30`.
  `LLM_REQUEST_FEE_MICROS` adds a flat fee per call.
  Keys may contain one `*` (`openrouter/*:free=0/0`): an exact name wins, then the
  longest matching pattern, then `default`. A value of `deny` (`openrouter/*=deny`)
  refuses the model for customers and hides it from their `/v1/models`, so the
  LiteLLM `openrouter/*` wildcard only exposes OpenRouter's free models to `bk_` keys:
  ```bash
  curl -s https://llm.packetwraith.site/v1/models -H "Authorization: Bearer bk_…" \
    | jq -r '.data[].id | select(endswith(":free"))'
  ```
- Upstream: the workstation llama-swap (`llama-swap-upstream`). To serve the in-cluster
  one instead set `LLM_UPSTREAM_URL: http://llama-swap.ai.svc.cluster.local:9931` in
  `apps/ai-bridge/gateway.yaml` (the NetworkPolicies already allow it).

## Runbook

### First deployment

1. Merge. `build-billing.yaml` tests, builds and pins `ghcr.io/<owner>/billing`; until
   then the `billing` Kustomization reports `ImagePullBackOff` (nothing else is affected).
   `build-product-research.yaml` rebuilds the gateway with metering.
2. CNPG creates the `billing` role and database; the pod applies the schema itself.
3. `http://billing.home.arpa` (LAN) or `https://account.packetwraith.site`: create an account.
   Give yourself credit to test:
   ```bash
   kubectl -n billing exec deploy/billing -- billing grant "4821 0937 5512 7730" 5
   kubectl -n billing exec deploy/billing -- billing balance "4821 0937 5512 7730"
   kubectl -n billing exec deploy/billing -- billing new-account     # for a friend, offline
   ```
   `PAYMENT_BACKEND` starts as `none`: the portal says payments are not switched on yet.

### Switch on BTCPay (Lightning via Bark, on-chain BTC, Polygon USDT)

`apps/btcpay/` self-hosts BTCPay Server (`btcpayserver` + `nbxplorer`) on the shared CNPG
cluster and `apps/bitcoind` (`mainnet`). Admin routes stay LAN-only (`http://btcpay.home.arpa`),
while `https://btcpay.packetwraith.site` exposes only checkout pages and store API calls
(`apps/btcpay/ingress-public-lockdown.yaml`).

> **Testing:** billing currently points at the public testnet demo
> (`https://testnet.demo.btcpayserver.org`, its store ID, API key and webhook secret). To move to
> the self-hosted instance, follow the steps below; step 4 swaps the commented `BTCPAY_URL` /
> `BTCPAY_STORE_ID` lines in `apps/billing/configmap.yaml`.

1. Open `http://btcpay.home.arpa`, register the initial admin user, and create the billing store.
   - **On-chain BTC (watch-only):** connect your wallet xpub/descriptor in Store → Wallets → Bitcoin
     (NBXplorer tracks `bitcoind`).
   - **Lightning (Bark, mainnet):** Server Settings → Plugins → install **Bark** (`BTCPayServer.Plugins.Bark`),
     restart BTCPay when prompted, and configure mainnet Bark under Store → Bark → Settings
     (no Lightning channels or inbound liquidity to manage; back up the Bark seed).
     *(Fallback if needed: `phoenixd` in-cluster with `type=phoenixd;server=http://...;password=...`.)*
   - **Stablecoins (USDT on Polygon):** Server Settings → Plugins → install **Tether USDt**
     (`BTCPayServer.Plugins.USDt`), restart BTCPay, and enable **Polygon** with a watch-only
     receiving address/xpub and a Polygon JSON-RPC endpoint (no hot keys in the cluster).
   - **Checkout defaults & minimums:** under Store → Settings → Checkout Experience, keep
     "Request customer email" **off**, set default payment method to **BTC (Lightning / off-chain)**,
     and set Payment Method Criteria:
     - `BTC-LN`: `>= $1.00`
     - `USDt-POLYGON`: `>= $5.00`
     - `BTC-CHAIN`: `>= $25.00` (prevents mining/consolidation fees from eating small top-ups).
2. API key with exactly the two permissions in [BTCPay API key permissions](#btcpay-api-key-permissions),
   limited to that store: `just rotate-secret billing-btcpay-key --manual`.
3. Webhook: Store → Webhooks → `https://account.packetwraith.site/api/v1/webhooks/btcpay`,
   events *Invoice settled*, *Invoice expired*, *Invoice invalid*, *Payment settled*
   (for late payments), secret from
   `sops decrypt --extract '["stringData"]["BTCPAY_WEBHOOK_SECRET"]' apps/billing/billing-secrets.sops.yaml`.
4. `apps/billing/configmap.yaml`: replace the testnet demo `BTCPAY_URL` / `BTCPAY_STORE_ID` with
   the commented self-hosted lines (`BTCPAY_URL: https://btcpay.packetwraith.site` and your store
   ID; keep `PAYMENT_BACKEND: btcpay`, `TOPUP_PRESETS: "500,1000,2500"`). Merge.

### BTCPay API key permissions

billing makes only three BTCPay Greenfield calls (`services/billing/src/pay/btcpay.rs`), so
the key needs only these two permissions, **restricted to the one billing store**:

| Permission | Shown in the BTCPay UI as | Used for |
|---|---|---|
| `btcpay.store.cancreateinvoice` | Create an invoice | `POST /api/v1/stores/{storeId}/invoices`: a top-up |
| `btcpay.store.canviewinvoices` | View invoices | `GET /api/v1/stores/{storeId}/invoices/{invoiceId}`: confirm payment (poller, and re-check after every webhook); also `GET .../invoices/{invoiceId}/payment-methods` to check a late payment is confirmed |

Click path (BTCPay 2.x; labels can differ slightly between versions):

1. Sign in as the store owner, open the account menu (top right) → **Manage Account** →
   **API Keys** → **Generate Key**.
2. Label it `billing (homelab)`.
3. Tick **Create an invoice** and **View invoices**. For each one, click **Select specific
   stores** and pick only the billing store, so the key cannot act on any other store.
4. Leave everything else unticked, then **Generate API Key**. Store it right away with
   `just rotate-secret billing-btcpay-key --manual`; BTCPay shows it once.

Do **not** grant anything broader. In particular, never grant:
- **Modify invoices** (`btcpay.store.canmodifyinvoices`): can mark invoices as settled, which would mint credit;
- **Modify store settings** (`btcpay.store.canmodifystoresettings`): can change the wallet payments go to;
- anything about **pull payments**, **payouts** or the **wallet**: can send funds out;
- **server** permissions or **Unrestricted access**: admin of the whole BTCPay server;
- **user / profile** permissions: your BTCPay account itself.

The webhook is configured by hand in the store (step 3 above) and needs no API
permission. If the key leaks, the worst an attacker can do is create invoices that pay
*you* and read invoice amounts and statuses (no customer identity is stored there). Revoke
it under **API Keys** and rotate with the same `just` command.

### Secrets

| Group | Rotation |
|---|---|
| `billing-db` | auto (role + DATABASE_URL together) |
| `billing-session-key` | auto (signs everyone out of the portal) |
| `billing-llm-service-token` | auto (billing + llm-gateway together) |
| `billing-btcpay-key`, `billing-btcpay-webhook` | manual (update BTCPay too) |
| `billing-account-pepper` | **never**: every account number would stop working |

### Moving to Google Cloud later

The service is a stateless container plus plain PostgreSQL (no extensions), so it runs
on Cloud Run or GKE with Cloud SQL unchanged: point `DATABASE_URL` at Cloud SQL (via the
Cloud SQL Auth Proxy sidecar, which also provides TLS), keep the secrets in Secret
Manager, and `pg_dump | pg_restore` the `billing` database. The account numbers keep
working as long as `ACCOUNT_PEPPER` moves with it.

## Not in this first slice

- `product-research` still has its own SQLite ledger (sats, L402). Next step: make its
  `/api/v1` and MCP tools call `billing` like the gateway does, then retire that ledger.
- Card payments (see above), local-currency display in the portal, and time-based passes.
- Optional TLS to Postgres (in-cluster traffic stays inside the node and NetworkPolicy).
