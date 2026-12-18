# 11 · Shared LLM models: one address, one key, a model name

Every provider key lives in one place, `apps/litellm/litellm-secrets.sops.yaml`, and every
model in one file, `apps/litellm/configmap.yaml`. Apps never hold provider keys or
endpoints: they talk to `llm-gateway`, which bills metered keys and forwards to LiteLLM.

```
 app ──► llm-gateway (ai-bridge) ──► LiteLLM (ai) ──► OpenRouter, workstation llama-swap,
          bills bk_ keys              model_list        Cloudflare, Gemini, …
```

## Connecting a new app

An app needs three settings and nothing per provider:

| Setting | Value |
|---|---|
| Base URL | In the cluster: `http://llm-gateway.ai-bridge.svc.cluster.local/v1`. On the LAN: `http://llm.home.arpa/v1` |
| Key | A funded `bk_` key with the `llm` scope from the billing portal (metered), or the gateway's owner key `LLM_PROXY_API_KEY` (`kubectl -n ai-bridge get secret llm-gateway`, unmetered) |
| Model | One of the shared names below, or any name from `GET /v1/models` |

In the cluster, also allow the app to reach the gateway: an egress rule to
`ai-bridge`/`llm-gateway` on TCP 8080 in the app's NetworkPolicy, and an ingress rule for
the app's namespace in `apps/ai-bridge/networkpolicy.yaml` (see `news` and `trailgraph` there).
Put the key in the app's own SOPS Secret and register it in `scripts/rotation.yaml`.

## Shared names

| Name | For | Today |
|---|---|---|
| `fast` | quick, short answers | `openrouter/free`, falls back to `lan/default` |
| `smart` | analysis, translation | `openrouter/free`, falls back to `lan/default` |
| `tools` | assistants and agents (tool calls) | `openrouter/free`, falls back to `lan/default` |

- **Switch every app at once:** change the `model:` of the name in `apps/litellm/configmap.yaml`.
  Reloader restarts LiteLLM; apps keep asking for the same name.
- **Switch one app:** change the name it asks for (e.g. Altera News `MODEL_ANALYSIS`).
- **A paid model:** give it its own name in `model_list` (the commented `claude` example) and a
  price in `LLM_PRICES` in `apps/ai-bridge/gateway.yaml`. The gateway bills by the name asked
  for and charges any unlisted name the `default` price, so a paid model left unpriced would be
  billed far below cost; use `<name>=deny` to keep it to the owner key.
- `default` can't be a model name: `LLM_PRICES` reserves it for the catch-all price.

Fallbacks only run when the first model errors (rate limit, outage, timeout). A reply that
arrives but is unusable, such as an answer with no JSON, does not trigger them.

## Adding a provider

1. Add its key to `apps/litellm/litellm-secrets.sops.yaml` (`sops apps/litellm/litellm-secrets.sops.yaml`)
   and an entry to `scripts/rotation.yaml`.
2. Add a `model_list` entry with `api_key: os.environ/<KEY_NAME>`.
3. If it is not on :443 on the internet, open its address in `apps/litellm/networkpolicy.yaml`.

Models added in the LiteLLM UI are kept in its database (`STORE_MODEL_IN_DB`), but their
credentials are encrypted with `LITELLM_MASTER_KEY` unless `LITELLM_SALT_KEY` is set, and
`llm-upstream-api-key` rotates the master key automatically. Prefer `configmap.yaml`.
