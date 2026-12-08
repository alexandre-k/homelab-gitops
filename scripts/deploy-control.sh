#!/usr/bin/env bash
# Deployment controls, the CLI twin of sec-sentinel's !emergency-stop / !resume / !merge.
# Works directly with kubectl + gh, so it still works when sec-sentinel or Hermes is down.
#
#   scripts/deploy-control.sh stop [APP] [--github-only|--cluster-only]
#   scripts/deploy-control.sh resume     [--github-only|--cluster-only]
#   scripts/deploy-control.sh merge PR [--force]
#
# APP: namespace/deployment, or a deployment name unique in the cluster.
# Uses the same annotations and NetworkPolicy names as sec-sentinel, so a stop from
# Matrix can be resumed here (and the reverse), and `just release` undoes a quarantine.
#   stop:   suspend every Flux Kustomization + HelmRelease, EMERGENCY_FREEZE=true on GitHub,
#           disable auto-merge on open PRs, optional deny-all + scale-to-0 of APP
#   resume: EMERGENCY_FREEZE=false and resume only what an emergency stop suspended
#   merge:  approve + squash-merge (auto-merge while CI is still running; --force = admin merge)
set -euo pipefail

FREEZE_VAR=${FREEZE_VAR:-EMERGENCY_FREEZE}
MARK=sec-sentinel.homelab.dev/suspended-by-emergency-stop
QLABEL=sec-sentinel.homelab.dev/quarantine
KINDS=(kustomizations.kustomize.toolkit.fluxcd.io helmreleases.helm.toolkit.fluxcd.io)

die() { echo "error: $*" >&2; exit 1; }
usage() { sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

cmd=${1:-}; [[ -n "$cmd" ]] || usage 1; shift
github=true cluster=true force=false args=()
for a in "$@"; do
  case "$a" in
    --github-only) cluster=false ;;
    --cluster-only) github=false ;;
    --force) force=true ;;
    -h|--help) usage ;;
    -*) die "unknown option $a" ;;
    *) args+=("$a") ;;
  esac
done

flux_suspend() { # $1 = true|false
  local suspend=$1 ts n=0 kind ns name state mark
  ts=$(date +%s)
  for kind in "${KINDS[@]}"; do
    while read -r ns name state mark; do
      [[ -n "$name" ]] || continue
      if [[ $suspend == true && $state != true ]]; then
        kubectl -n "$ns" annotate --overwrite "$kind/$name" "$MARK=$ts" >/dev/null
        kubectl -n "$ns" patch "$kind/$name" --type merge -p '{"spec":{"suspend":true}}' >/dev/null
        n=$((n + 1))
      elif [[ $suspend == false && $mark != "<none>" ]]; then
        kubectl -n "$ns" patch "$kind/$name" --type merge -p '{"spec":{"suspend":false}}' >/dev/null
        kubectl -n "$ns" annotate --overwrite "$kind/$name" "$MARK-" "reconcile.fluxcd.io/requestedAt=$ts" >/dev/null
        n=$((n + 1))
      fi
    done < <(kubectl get "$kind" -A -o json 2>/dev/null | jq -r --arg m "$MARK" \
      '.items[] | [.metadata.namespace, .metadata.name, (.spec.suspend // false), (.metadata.annotations[$m] // "<none>")] | @tsv')
  done
  echo "• Flux: $([[ $suspend == true ]] && echo suspended || echo resumed) $n object(s)"
}

quarantine() {
  local app=$1 ns name replicas policy
  if [[ "$app" == */* ]]; then
    ns=${app%%/*} name=${app#*/}
  else
    name=$app
    mapfile -t hits < <(kubectl get deploy -A --field-selector "metadata.name=$name" --no-headers -o custom-columns=NS:.metadata.namespace)
    [[ ${#hits[@]} -eq 1 ]] || die "deployment $name: ${#hits[@]} matches; use namespace/name"
    ns=${hits[0]}
  fi
  case "$ns" in kube-system|kube-public|flux-system|security|monitoring|cloudflare|external-dns|reloader|cert-manager|cnpg-system)
    die "refusing to quarantine in protected namespace $ns" ;;
  esac
  policy="sec-sentinel-quarantine-${name}"; policy=${policy:0:63}; policy=${policy%-}
  kubectl -n "$ns" get deploy "$name" -o json \
    | jq --arg p "$policy" --arg l "$QLABEL" --arg ts "$(date +%s)" --arg n "$name" '{
        apiVersion: "networking.k8s.io/v1", kind: "NetworkPolicy",
        metadata: {name: $p, namespace: .metadata.namespace,
          labels: {($l): "true", "app.kubernetes.io/managed-by": "sec-sentinel"},
          annotations: {"sec-sentinel.homelab.dev/quarantined-at": $ts, "sec-sentinel.homelab.dev/target": ("deployment/" + $n)}},
        spec: {podSelector: .spec.selector, policyTypes: ["Ingress", "Egress"]}}' \
    | kubectl apply -f - >/dev/null
  if [[ -n "$(kubectl -n "$ns" get deploy "$name" -o jsonpath='{.metadata.annotations.sec-sentinel\.homelab\.dev/quarantined-replicas}')" ]]; then
    echo "• $ns/$name already quarantined"; return 0
  fi
  replicas=$(kubectl -n "$ns" get deploy "$name" -o jsonpath='{.spec.replicas}')
  kubectl -n "$ns" annotate --overwrite deploy "$name" \
    kustomize.toolkit.fluxcd.io/reconcile=disabled "sec-sentinel.homelab.dev/quarantined-replicas=${replicas:-1}" >/dev/null
  kubectl -n "$ns" scale deploy "$name" --replicas=0 >/dev/null
  echo "• quarantined $ns/$name: deny-all NetworkPolicy $policy, scaled to 0 (was ${replicas:-1}); undo: just release $ns $name"
}

gh_freeze() { # $1 = true|false
  gh variable set "$FREEZE_VAR" --body "$1" >/dev/null
  echo "• GitHub $FREEZE_VAR=$1"
  if [[ $1 == true ]]; then
    local n=0 pr
    for pr in $(gh pr list --state open --limit 100 --json number,autoMergeRequest --jq '.[] | select(.autoMergeRequest != null) | .number'); do
      gh pr merge "$pr" --disable-auto >/dev/null && n=$((n + 1))
    done
    echo "• auto-merge disabled on $n open PR(s)"
  fi
}

case "$cmd" in
  stop|emergency-stop)
    echo "🛑 EMERGENCY STOP"
    if [[ $cluster == true ]]; then
      flux_suspend true
      [[ ${#args[@]} -gt 0 ]] && quarantine "${args[0]}"
    elif [[ ${#args[@]} -gt 0 ]]; then
      gh variable set EMERGENCY_QUARANTINE --body "${args[0]}" >/dev/null
      echo "• EMERGENCY_QUARANTINE=${args[0]} (sec-sentinel isolates it within ~30 s)"
    fi
    [[ $github == true ]] && gh_freeze true
    echo "Undo: just resume-deployments"
    ;;
  resume)
    echo "▶️ RESUME"
    [[ $github == true ]] && gh_freeze false
    [[ $cluster == true ]] && flux_suspend false
    true
    ;;
  merge|approve)
    pr=${args[0]:-}; pr=${pr#\#}
    [[ "$pr" =~ ^[0-9]+$ ]] || die "usage: merge PR_NUMBER [--force]"
    if [[ $force != true && "$(gh variable get "$FREEZE_VAR" 2>/dev/null || true)" == true ]]; then
      die "$FREEZE_VAR is active. Resume first, or pass --force."
    fi
    gh pr review "$pr" --approve --body "Approved via deploy-control" 2>/dev/null || echo "(approval skipped: own PR or already approved)"
    if [[ $force == true ]]; then
      gh pr merge "$pr" --squash --admin
      echo "✅ #$pr merged (forced)"
    else
      gh pr merge "$pr" --squash --auto
      echo "✅ #$pr: squash auto-merge enabled; GitHub merges it once the required checks pass"
    fi
    ;;
  *) usage 1 ;;
esac
