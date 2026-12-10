#!/usr/bin/env bash
# Copy the contents of one PVC into another, within a cluster or across clusters
# (e.g. home k3s -> GKE). Works with any StorageClass on either side, so it is the
# data-move step when a cluster's app-data backend changes.
# Guide: infrastructure/app-data-storage/README.md ("Moving an app to another backend").
#
# Usage:
#   scripts/copy-app-data.sh [options] SRC_CONTEXT SRC_NAMESPACE SRC_PVC DST_CONTEXT DST_NAMESPACE DST_PVC
#
# Options:
#   --replace     empty the destination first (default: refuse a non-empty destination)
#   --uid N       run the copy pods as UID/GID N instead of root (needed in namespaces
#                 that enforce the "restricted" Pod Security level; ownership of the
#                 copied files then becomes N)
#   --dry-run     print what would be done, start nothing
#
# Stop the app on BOTH sides first (scale to 0): the copy must not race a writer,
# and a ReadWriteOnce disk may be attached elsewhere. Files, ownership (numeric, as root),
# modes, symlinks and timestamps are kept. The stream goes through this machine:
# kubectl exec tar | kubectl exec tar.
set -euo pipefail

IMAGE="docker.io/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec"
replace=0 uid="" dry=0
while [[ $# -gt 0 && "$1" == --* ]]; do
  case "$1" in
    --replace) replace=1 ;;
    --uid) uid="${2:?--uid needs a number}"; shift ;;
    --dry-run) dry=1 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
[[ $# -eq 6 ]] || { sed -n '2,20p' "$0"; exit 2; }
src_ctx=$1 src_ns=$2 src_pvc=$3 dst_ctx=$4 dst_ns=$5 dst_pvc=$6
[[ -z "$uid" || "$uid" =~ ^[0-9]+$ ]] || { echo "--uid must be a number" >&2; exit 2; }

pod="copy-app-data-$(date +%s)"

for side in src dst; do
  ctx_var="${side}_ctx" ns_var="${side}_ns" pvc_var="${side}_pvc"
  if ! kubectl --context "${!ctx_var}" -n "${!ns_var}" get pvc "${!pvc_var}" >/dev/null; then
    echo "PVC ${!ns_var}/${!pvc_var} not found in context ${!ctx_var}" >&2; exit 1
  fi
done

if [[ $dry == 1 ]]; then
  echo "would copy ${src_ctx}:${src_ns}/${src_pvc} -> ${dst_ctx}:${dst_ns}/${dst_pvc}" \
    "(pods $pod, ${uid:+uid $uid, }replace=$replace)"
  exit 0
fi

manifest() { # $1 namespace, $2 pvc, $3 read-only (true|false)
  local sc caps
  if [[ -n "$uid" ]]; then
    sc="securityContext: {runAsNonRoot: true, runAsUser: $uid, runAsGroup: $uid, fsGroup: $uid, seccompProfile: {type: RuntimeDefault}}"
    caps=''
  else
    # Root, with only what keeping ownership and modes needs (all allowed by the
    # "baseline" Pod Security level).
    sc="securityContext: {runAsUser: 0, seccompProfile: {type: RuntimeDefault}}"
    caps='"CHOWN", "FOWNER", "FSETID", "DAC_OVERRIDE"'
  fi
  cat <<EOF
apiVersion: v1
kind: Pod
metadata:
  name: $pod
  namespace: $1
  labels: {app.kubernetes.io/name: copy-app-data}
spec:
  restartPolicy: Never
  $sc
  containers:
    - name: copy
      image: $IMAGE
      command: ["sleep", "86400"]
      securityContext: {allowPrivilegeEscalation: false, capabilities: {drop: ["ALL"], add: [$caps]}}
      volumeMounts: [{name: data, mountPath: /data, readOnly: $3}]
  volumes:
    - name: data
      persistentVolumeClaim: {claimName: $2, readOnly: $3}
EOF
}

cleanup() {
  kubectl --context "$src_ctx" -n "$src_ns" delete pod "$pod" --ignore-not-found --wait=false >/dev/null 2>&1 || true
  kubectl --context "$dst_ctx" -n "$dst_ns" delete pod "$pod" --ignore-not-found --wait=false >/dev/null 2>&1 || true
}
trap cleanup EXIT

manifest "$src_ns" "$src_pvc" true  | kubectl --context "$src_ctx" apply -f - >/dev/null
manifest "$dst_ns" "$dst_pvc" false | kubectl --context "$dst_ctx" apply -f - >/dev/null

echo "▶ waiting for copy pods (a new disk is provisioned now if the destination PVC is unbound)"
kubectl --context "$src_ctx" -n "$src_ns" wait --for=condition=Ready "pod/$pod" --timeout=10m >/dev/null
kubectl --context "$dst_ctx" -n "$dst_ns" wait --for=condition=Ready "pod/$pod" --timeout=10m >/dev/null

dst_exec() { kubectl --context "$dst_ctx" -n "$dst_ns" exec -i "$pod" -- "$@"; }
src_exec() { kubectl --context "$src_ctx" -n "$src_ns" exec -i "$pod" -- "$@"; }

existing=$(dst_exec sh -c 'ls -A /data | grep -v "^lost+found$" | head -1' || true)
if [[ -n "$existing" ]]; then
  if [[ $replace == 1 ]]; then
    echo "▶ emptying destination (--replace)"
    dst_exec sh -c 'find /data -mindepth 1 -maxdepth 1 ! -name lost+found -exec rm -rf {} +'
  else
    echo "destination ${dst_ns}/${dst_pvc} is not empty (found '$existing'); pass --replace to overwrite it" >&2
    exit 1
  fi
fi

size=$(src_exec du -sh /data | cut -f1)
echo "▶ copying $size: ${src_ctx}:${src_ns}/${src_pvc} -> ${dst_ctx}:${dst_ns}/${dst_pvc}"
src_exec tar -C /data -cf - . | dst_exec tar -C /data -xf - --numeric-owner

src_n=$(src_exec sh -c 'find /data ! -path "/data/lost+found*" | wc -l')
dst_n=$(dst_exec sh -c 'find /data ! -path "/data/lost+found*" | wc -l')
echo "  entries: source $src_n, destination $dst_n"
if [[ "$src_n" != "$dst_n" ]]; then
  echo "entry counts differ; check before starting the app" >&2
  exit 1
fi
echo "✓ done. Start the app on the destination and check it before deleting the source."
