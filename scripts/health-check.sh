#!/usr/bin/env bash
# Cluster-wide health gate: exits non-zero if anything is degraded.
#   - every Flux Kustomization / HelmRelease / source is Ready
#   - every Deployment / StatefulSet / DaemonSet has all replicas updated + available
#   - no pod is CrashLooping, ImagePullBackOff, Pending, or has unready containers
# Usage: scripts/health-check.sh [--wait SECONDS]
set -euo pipefail

wait_s=0
if [[ "${1:-}" == "--wait" ]]; then wait_s="${2:?--wait needs seconds}"; fi

check() {
  local bad=0 out

  out=$(kubectl get kustomizations.kustomize.toolkit.fluxcd.io,helmreleases.helm.toolkit.fluxcd.io,gitrepositories.source.toolkit.fluxcd.io,helmrepositories.source.toolkit.fluxcd.io,ocirepositories.source.toolkit.fluxcd.io \
    -A -o json | jq -r '
      .items[]
      | select(.spec.suspend != true)
      | select(([.status.conditions[]? | select(.type == "Ready" and .status == "True")] | length) == 0)
      | "\(.kind)/\(.metadata.namespace)/\(.metadata.name): \([.status.conditions[]? | select(.type == "Ready") | .message][0] // "not ready")"')
  if [[ -n "$out" ]]; then echo "✗ Flux objects not Ready:"; sed 's/^/    /' <<<"$out"; bad=1; fi

  out=$(kubectl get deployments,statefulsets,daemonsets -A -o json | jq -r '
      .items[]
      | select((.spec.replicas // 1) > 0 or .kind == "DaemonSet")
      | if .kind == "DaemonSet" then
          select((.status.numberAvailable // 0) < .status.desiredNumberScheduled
                 or (.status.updatedNumberScheduled // 0) < .status.desiredNumberScheduled)
        else
          select((.status.availableReplicas // 0) < .spec.replicas
                 or (.status.updatedReplicas // 0) < .spec.replicas)
        end
      | "\(.kind)/\(.metadata.namespace)/\(.metadata.name)"')
  if [[ -n "$out" ]]; then echo "✗ Workloads not fully rolled out:"; sed 's/^/    /' <<<"$out"; bad=1; fi

  out=$(kubectl get pods -A -o json | jq -r '
      .items[]
      | select(.status.phase != "Succeeded")
      | select(.metadata.ownerReferences[0].kind != "Job" or .status.phase == "Failed")
      | . as $p
      | ([.status.containerStatuses[]? | select(.ready != true)
          | (.state.waiting.reason // .state.terminated.reason // "NotReady")]) as $r
      | select($p.status.phase != "Running" or ($r | length) > 0)
      | "\($p.metadata.namespace)/\($p.metadata.name): \($p.status.phase) \($r | unique | join(","))"')
  if [[ -n "$out" ]]; then echo "✗ Degraded pods:"; sed 's/^/    /' <<<"$out"; bad=1; fi

  return "$bad"
}

deadline=$(( $(date +%s) + wait_s ))
until check; do
  if (( $(date +%s) >= deadline )); then echo "health check FAILED"; exit 1; fi
  echo "… retrying in 15s"; sleep 15
done
echo "✓ cluster healthy: all Flux objects Ready, all workloads available, zero degraded pods"
