#!/usr/bin/env bash
# Scaffold a sandboxed quick app (templates/quick-app-sandbox) and expose it.
#
#   scripts/new-app.sh NAME IMAGE[:TAG] [--port 8080] [--internet] [--no-route]
#
# Creates apps/qa-NAME/ (namespace with Pod Security "restricted" + HelmRelease),
# registers it in apps/kustomization.yaml and adds NAME.<zone> to the single
# Cloudflare route list (edge: true, so sec-sentinel sees its traffic).
# Nothing is applied: commit + push (or open a PR) and Flux deploys it.
set -euo pipefail
cd "$(dirname "$0")/.."

usage() { sed -n '2,10p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }
[[ $# -ge 2 ]] || usage 1
name=$1 image=$2; shift 2
port=8080 internet=false route=true
while [[ $# -gt 0 ]]; do
  case "$1" in
    --port) port=${2:?}; shift 2 ;;
    --internet) internet=true; shift ;;
    --no-route) route=false; shift ;;
    -h|--help) usage ;;
    *) echo "unknown option $1" >&2; usage 1 ;;
  esac
done

[[ "$name" =~ ^[a-z0-9]([-a-z0-9]{0,38}[a-z0-9])?$ ]] || { echo "NAME must be a DNS label (a-z0-9-, max 40)" >&2; exit 1; }
if ! [[ "$port" =~ ^[0-9]+$ ]] || (( port <= 1024 || port >= 65536 )); then
  echo "--port must be 1025-65535 (no root, no capabilities)" >&2; exit 1
fi
repo=${image%:*}; tag=${image##*:}
if [[ "$repo" == "$image" || "$tag" == */* ]]; then echo "IMAGE needs an explicit tag (repo:tag); :latest is not allowed" >&2; exit 1; fi
[[ "$tag" != latest ]] || { echo "pin a real version instead of :latest" >&2; exit 1; }

ns="qa-${name}"
dir="apps/${ns}"
[[ ! -e "$dir" ]] || { echo "$dir already exists" >&2; exit 1; }
mkdir -p "$dir"

cat > "$dir/namespace.yaml" <<YAML
apiVersion: v1
kind: Namespace
metadata:
  name: ${ns}
  labels:
    sandbox.homelab.dev/quick-app: "true"
    # Admission rejects anything privileged, root, or with extra capabilities.
    pod-security.kubernetes.io/enforce: restricted
    pod-security.kubernetes.io/warn: restricted
YAML

cat > "$dir/helmrelease.yaml" <<YAML
# Quick app "${name}": isolated by templates/quick-app-sandbox
# (ingress only from the tunnel/Traefik, egress DNS-only$( [[ $internet == true ]] && echo " + public internet 80/443" ), non-root, read-only).
apiVersion: helm.toolkit.fluxcd.io/v2
kind: HelmRelease
metadata:
  name: ${name}
  namespace: ${ns}
spec:
  interval: 30m
  chart:
    spec:
      chart: ./templates/quick-app-sandbox
      reconcileStrategy: Revision
      sourceRef:
        kind: GitRepository
        name: flux-system
        namespace: flux-system
  install:
    remediation:
      retries: 3
  upgrade:
    remediation:
      retries: 3
  values:
    image:
      repository: ${repo}
      tag: "${tag}"
    port: ${port}
    egress:
      internet: ${internet}
    # env:
    #   LOG_LEVEL: info
    # envFromSecret: ${name}-secrets   # add a ${name}-secrets.sops.yaml + list it in kustomization.yaml
YAML

cat > "$dir/kustomization.yaml" <<YAML
apiVersion: kustomize.config.k8s.io/v1beta1
kind: Kustomization
resources:
- namespace.yaml
- helmrelease.yaml
YAML

python3 - "$ns" <<'PY'
import re, sys
ns = sys.argv[1]
p = "apps/kustomization.yaml"
lines = open(p).read().splitlines()
entry = f"  - {ns}"
if entry not in lines:
    idx = max(i for i, l in enumerate(lines) if re.match(r"^\s+#?\s*- ", l))
    lines.insert(idx + 1, entry)
    open(p, "w").write("\n".join(lines) + "\n")
PY

host=""
if [[ $route == true ]]; then
  hr=apps/cloudflare/helmrelease.yaml
  zone=$(sed -nE 's/^ +zone: *"?([^"]+)"?$/\1/p' "$hr" | head -1)
  host="${name}.${zone}"
  grep -q "hostname: ${host}$" "$hr" && { echo "route ${host} already exists" >&2; exit 1; }
  # `routes:` is the last list in the file: append the entry at its end.
  python3 - "$hr" "$host" "$name" "$ns" <<'PY'
import sys
path, host, name, ns = sys.argv[1:]
lines = open(path).read().rstrip("\n").splitlines()
start = next(i for i, l in enumerate(lines) if l.strip() == "routes:")
indent = len(lines[start]) - len(lines[start].lstrip())
end = start + 1
while end < len(lines) and (not lines[end].strip() or len(lines[end]) - len(lines[end].lstrip()) > indent):
    end += 1
item = " " * (indent + 2)
lines[end:end] = [
    f"{item}- hostname: {host}",
    f"{item}  service: http://{name}.{ns}.svc.cluster.local:80",
    f"{item}  edge: true   # quick app: sandboxed, access-logged",
]
open(path, "w").write("\n".join(lines) + "\n")
PY
fi

echo "✓ scaffolded ${dir}/ (namespace ${ns}, HelmRelease ${name})"
[[ -n "$host" ]] && echo "✓ route https://${host} → ${name}.${ns}:80 added to apps/cloudflare/helmrelease.yaml"
cat <<TXT

Next:
  just validate                      # render + schema-check
  git add ${dir} apps/kustomization.yaml apps/cloudflare/helmrelease.yaml
  git commit -m "feat(${ns}): add quick app ${name}" && git push   # or open a PR (CI scans the image)
Remove later: delete ${dir}, its line in apps/kustomization.yaml and its route; Flux prunes everything.
TXT
