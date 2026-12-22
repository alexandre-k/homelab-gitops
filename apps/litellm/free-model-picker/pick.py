#!/usr/bin/env python3
"""Keep LiteLLM's shared names (fast, smart, tools) on free OpenRouter models that work.

Each run reads OpenRouter's public model list and keeps the free models that take
text in and out, support tool calls and JSON output, and have a long enough context.
It adds the best few under each shared name, then removes the ones it added on an
earlier run that are no longer on the list. Models in the config file are never
touched, so the names keep working if OpenRouter can't be reached.

Standard library only. Needs LITELLM_MASTER_KEY and OPENROUTER_API_KEY.
"""
import json
import os
import re
import sys
import urllib.request

LITELLM = os.environ.get("LITELLM_URL", "http://litellm.ai.svc.cluster.local:4000").rstrip("/")
MODELS_URL = os.environ.get("OPENROUTER_MODELS_URL", "https://openrouter.ai/api/v1/models")
NAMES = [n.strip() for n in os.environ.get("NAMES", "fast,smart,tools").split(",") if n.strip()]
KEEP = int(os.environ.get("KEEP", "4"))
MIN_CONTEXT = int(os.environ.get("MIN_CONTEXT", "64000"))
# Free models that are not chat models: routers, rerankers, embedders, classifiers.
SKIP = re.compile(os.environ.get("SKIP", r"decider|rerank|embed|guard|moderat|safety|classif|judge"), re.I)
TAG = "free_model_picker"
# Names whose models answer without reasoning first: free reasoning models can use
# the whole token budget thinking and never write the JSON an app asked for.
NO_REASONING = {n.strip() for n in os.environ.get("NO_REASONING", "fast,smart").split(",") if n.strip()}


def effort(name):
    return "none" if name in NO_REASONING else None


def call(method, url, body=None, auth=True):
    headers = {"Content-Type": "application/json", "User-Agent": "homelab-free-model-picker"}
    if auth:
        headers["Authorization"] = "Bearer " + os.environ["LITELLM_MASTER_KEY"]
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.load(r)


def usable(m):
    mid = m.get("id", "")
    if not mid.endswith(":free") or SKIP.search(mid):
        return False
    params = set(m.get("supported_parameters") or [])
    if "tools" not in params or not params & {"response_format", "structured_outputs"}:
        return False
    arch = m.get("architecture") or {}
    if "text" not in (arch.get("input_modalities") or ["text"]) or "text" not in (arch.get("output_modalities") or ["text"]):
        return False
    if (m.get("context_length") or 0) < MIN_CONTEXT:
        return False
    price = m.get("pricing") or {}
    return not any(float(price.get(k) or 0) for k in ("prompt", "completion", "request"))


def pick(models):
    """The KEEP best free chat models: longest context first, then newest."""
    ok = [m for m in models if usable(m)]
    ok.sort(key=lambda m: (m.get("context_length") or 0, m.get("created") or 0), reverse=True)
    return ok[:KEEP]


def main():
    picked = pick(call("GET", MODELS_URL, auth=False).get("data") or [])
    if not picked:
        print("no free model fits; keeping the current ones")
        return 0
    print("free models picked:", ", ".join(m["id"] for m in picked))
    deployed = call("GET", LITELLM + "/model/info").get("data") or []
    mine = {}
    for d in deployed:
        info = d.get("model_info") or {}
        if info.get(TAG) and info.get("id"):
            # The reasoning setting is part of the key, so a model added with an
            # older setting is replaced, not kept.
            mine[(d.get("model_name"), (d.get("litellm_params") or {}).get("model"), info.get("reasoning_effort"))] = info["id"]
    want = [(n, "openrouter/" + m["id"], effort(n)) for n in NAMES for m in picked]
    # Add first, then remove, so a name never has fewer models than before.
    for name, model, eff in want:
        if (name, model, eff) not in mine:
            params = {"model": model, "api_key": os.environ["OPENROUTER_API_KEY"]}
            info = {TAG: True}
            if eff:
                params["reasoning_effort"] = eff
                info["reasoning_effort"] = eff
            call("POST", LITELLM + "/model/new", {"model_name": name, "litellm_params": params, "model_info": info})
            print("added", name, model, "reasoning " + eff if eff else "")
    for (name, model, eff), mid in mine.items():
        if (name, model, eff) not in want:
            call("POST", LITELLM + "/model/delete", {"id": mid})
            print("removed", name, model)
    return 0


if __name__ == "__main__":
    sys.exit(main())
