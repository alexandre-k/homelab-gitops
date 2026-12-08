# Operations entrypoint. `just` lists recipes. See OPERATIONS.md.
set shell := ["bash", "-euo", "pipefail", "-c"]
set dotenv-load := true

default:
    @just --list --unsorted

# ── Cluster lifecycle ─────────────────────────────────────────────────────────

# Provision / re-converge a node: k3s, Flux, SOPS key, full reconcile (idempotent)
bootstrap:
    scripts/bootstrap.sh

# Force Flux to re-fetch all sources and re-apply everything now
reconcile:
    scripts/flux-force-reconcile.sh

# Exit non-zero unless every Flux object is Ready and no pod is degraded
health wait="0":
    scripts/health-check.sh --wait {{wait}}

# ── Public domains (single source: apps/cloudflare/helmrelease.yaml) ─────────

# List public hostnames and where they route
domains:
    @yq -r '.spec.values.routes[] | "\(.hostname)\t→ \(.service)"' apps/cloudflare/helmrelease.yaml | column -t -s $'\t'

# One-time: let external-dns take over CNAMEs created by `cloudflared tunnel route dns`
cf-adopt-dns *flags:
    scripts/cf-adopt-dns.sh {{flags}}

# ── Secrets ──────────────────────────────────────────────────────────────────

# List rotatable credentials (auto = included in rotate-secrets)
secrets:
    scripts/rotate.py list

# Rotate every auto credential, commit, push, wait for Reloader rollouts
rotate-secrets:
    scripts/rotate.py rotate --all --commit --push --verify

# Rotate one or more groups (`--manual` to type a value, `--dry-run` to preview)
rotate-secret +args:
    scripts/rotate.py rotate {{args}} --commit --push --verify

# Edit a SOPS file in $EDITOR
edit-secret file:
    sops {{file}}

# ── Quick apps & security ────────────────────────────────────────────────────

# Scaffold a sandboxed quick app: just new-app NAME IMAGE:TAG [--port N] [--internet] [--no-route]
new-app name image *flags:
    scripts/new-app.sh {{name}} {{image}} {{flags}}

# Security digest (same as asking Hermes "is security ok?")
sec-pulse hours="24":
    kubectl -n security exec deploy/sec-sentinel -- sec-sentinel pulse {{hours}}

# Connections / processes of a pod or workload
sec-inspect namespace pod="":
    kubectl -n security exec deploy/sec-sentinel -- sec-sentinel inspect {{namespace}} {{pod}}

# Isolate a workload (first run prints a code; re-run with `--confirm CODE`, optionally `--scale-zero`)
quarantine namespace deployment *flags:
    kubectl -n security exec deploy/sec-sentinel -- sec-sentinel quarantine {{namespace}} {{deployment}} {{flags}}

# Undo quarantine
release namespace deployment:
    kubectl -n security exec deploy/sec-sentinel -- sec-sentinel release {{namespace}} {{deployment}}

# ── product-research & LLM bridge (docs/07) ─────────────────────────────────

# Where llama-swap-upstream points now (workstation IP:port)
llm-upstream:
    @kubectl -n ai-bridge get endpointslice llama-swap-upstream-workstation -o jsonpath='{.endpoints[0].addresses[0]}:{.ports[0].port}{"\n"}'

# Repoint llama-swap-upstream by hand: just llm-upstream-set 192.168.8.176 [8080]
llm-upstream-set ip port="8080":
    kubectl -n ai-bridge patch endpointslice llama-swap-upstream-workstation --type merge -p '{"endpoints":[{"addresses":["{{ip}}"],"conditions":{"ready":true}}],"ports":[{"name":"http","port":{{port}},"protocol":"TCP"}]}'

# Print a product-research secret (UI_ADMIN_PASSWORD, MCP_INTERNAL_TOKENS, ...) or an ai-bridge one
pr-secret key:
    @f=apps/product-research/product-research-secrets.sops.yaml; sops decrypt --extract '["stringData"]["{{key}}"]' $f 2>/dev/null || sops decrypt --extract '["stringData"]["{{key}}"]' apps/ai-bridge/llm-gateway-secrets.sops.yaml; echo

# ── Deployment controls (same actions as Matrix !emergency-stop / !resume / !merge) ──

# Halt all deployments: suspend Flux, EMERGENCY_FREEZE=true, optionally isolate APP (ns/name)
emergency-stop app="":
    scripts/deploy-control.sh stop {{app}}

# Lift the freeze and resume what emergency-stop suspended
resume-deployments:
    scripts/deploy-control.sh resume

# Approve + squash-merge a PR (auto-merge while CI runs): just merge-pr 42 [--force]
merge-pr number *flags:
    scripts/deploy-control.sh merge {{number}} {{flags}}

# ── Incident response ────────────────────────────────────────────────────────

# CVE response: merge security PRs, rotate keys, force reconcile, health gate
incident-patch:
    scripts/incident-patch.sh

# ── Validation (same checks as CI) ───────────────────────────────────────────

# Build every Kustomization, render charts, schema-check, verify SOPS coverage
validate:
    scripts/validate.sh
