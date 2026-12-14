#!/usr/bin/env bash
# Force Flux to re-fetch every source (Git, Helm, OCI, image repositories) and
# re-apply every Kustomization and HelmRelease *now*, instead of on their interval.
# HelmReleases also get forceAt, which runs a one-off upgrade even when the chart
# version is unchanged (picks up re-pushed images on mutable tags).
set -euo pipefail

ts=$(date -u +%Y-%m-%dT%H:%M:%SZ)

annotate_all() {
  local resource=$1; shift
  if kubectl get "$resource" -A -o name >/dev/null 2>&1; then
    kubectl get "$resource" -A -o jsonpath='{range .items[*]}{.metadata.namespace}{" "}{.metadata.name}{"\n"}{end}' |
      while read -r ns name; do
        [[ -n "$name" ]] || continue
        kubectl -n "$ns" annotate "$resource" "$name" --overwrite "$@" >/dev/null
        echo "  ↻ $resource $ns/$name"
      done
  fi
}

echo "▶ sources"
flux reconcile source git flux-system -n flux-system
for r in helmrepositories.source.toolkit.fluxcd.io ocirepositories.source.toolkit.fluxcd.io \
         imagerepositories.image.toolkit.fluxcd.io imagepolicies.image.toolkit.fluxcd.io; do
  annotate_all "$r" "reconcile.fluxcd.io/requestedAt=$ts"
done

echo "▶ kustomizations (in dependency order)"
for ks in flux-system app-data-storage infrastructure infrastructure-config apps billing ai-bridge product-research; do
  flux reconcile kustomization "$ks" -n flux-system --timeout=15m
done

echo "▶ helmreleases (forced upgrade)"
annotate_all helmreleases.helm.toolkit.fluxcd.io "reconcile.fluxcd.io/requestedAt=$ts" "reconcile.fluxcd.io/forceAt=$ts"
