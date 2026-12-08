#!/usr/bin/env bash
# Emergency CVE response: pull fixes in, rotate every rotatable credential,
# force Flux to re-apply everything, and prove the cluster is healthy.
#
#   MERGE_SECURITY_PRS=0   do not auto-merge open Renovate PRs labelled "security"
#   SKIP_ROTATION=1        patch only
set -euo pipefail
cd "$(dirname "$0")/.."

step() { printf '\n\033[1;31m▶ %s\033[0m\n' "$*"; }

step "1/5 merge green security PRs"
if [[ "${MERGE_SECURITY_PRS:-1}" == 1 ]] && command -v gh >/dev/null 2>&1; then
  gh pr list --label security --state open --json number,title --jq '.[] | "\(.number)\t\(.title)"' |
    while IFS=$'\t' read -r n title; do
      echo "  merging #$n $title"
      gh pr merge "$n" --squash --delete-branch || echo "  ! #$n not mergeable (checks failing?), skipped"
    done
else
  echo "  skipped (gh missing or MERGE_SECURITY_PRS=0)"
fi
git pull --rebase --autostash

step "2/5 rotate credentials"
if [[ "${SKIP_ROTATION:-}" == 1 ]]; then
  echo "  skipped (SKIP_ROTATION=1)"
else
  # Groups that cannot run (e.g. no Cloudflare token in env) are skipped and reported.
  scripts/rotate.py rotate --all --commit --push || echo "  ! rotation failed (see above); continuing with patching"
fi

step "3/5 force Flux reconciliation (sources, kustomizations, helm upgrades)"
scripts/flux-force-reconcile.sh

step "4/5 wait for Reloader rollouts of rotated secrets"
if [[ "${SKIP_ROTATION:-}" != 1 && -f .rotation-report.json ]]; then scripts/rotate.py verify; fi

step "5/5 cluster health"
scripts/health-check.sh --wait 900
