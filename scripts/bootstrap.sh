#!/usr/bin/env bash
# Idempotent cluster bootstrap. Safe to re-run at any time: every step checks
# current state first and only converges what is missing. Nothing is committed
# to Git (unlike `flux bootstrap`): Flux is installed from the manifests already
# in clusters/prod/flux-system.
#
#   AGE_KEY_FILE     age private key for SOPS      (default ~/.config/sops/age/keys.txt)
#   FLUX_SSH_KEY     deploy key with read access   (only needed the first time)
#   GIT_URL          repo URL                      (default: read from gotk-sync.yaml)
#   K3S_VERSION      k3s version to install        (default v1.35.0+k3s1; ignored if k3s exists)
#   SKIP_K3S=1       never install k3s (NixOS, managed nodes, remote clusters)
set -euo pipefail

cd "$(dirname "$0")/.."
FLUX_DIR=clusters/prod/flux-system
AGE_KEY_FILE=${AGE_KEY_FILE:-$HOME/.config/sops/age/keys.txt}
K3S_VERSION=${K3S_VERSION:-v1.35.0+k3s1}
FLUX_VERSION=$(sed -nE 's/^# Flux Version: v?(.*)$/\1/p' "$FLUX_DIR/gotk-components.yaml")
GIT_URL=${GIT_URL:-$(sed -nE 's/^ *url: (ssh:.*)$/\1/p' "$FLUX_DIR/gotk-sync.yaml" | head -1)}

step() { printf '\n\033[1m▶ %s\033[0m\n' "$*"; }
ok()   { printf '  ✓ %s\n' "$*"; }

# 1. k3s ----------------------------------------------------------------------
step "k3s"
if command -v k3s >/dev/null 2>&1 || [[ "${SKIP_K3S:-}" == 1 ]]; then
  ok "k3s present (or SKIP_K3S=1), not touching it"
elif [[ -e /etc/NIXOS ]]; then
  echo "  NixOS detected: enable k3s declaratively (services.k3s.enable = true;), rebuild, re-run." >&2
  exit 1
else
  curl -sfL https://get.k3s.io | INSTALL_K3S_VERSION="$K3S_VERSION" sh -s - server --write-kubeconfig-mode=0640
  ok "installed k3s $K3S_VERSION"
fi
if [[ -z "${KUBECONFIG:-}" && ! -f "$HOME/.kube/config" && -r /etc/rancher/k3s/k3s.yaml ]]; then
  export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
fi
kubectl wait --for=condition=Ready node --all --timeout=300s >/dev/null
ok "nodes Ready"

# 2. flux CLI -----------------------------------------------------------------
step "flux CLI v$FLUX_VERSION"
if ! command -v flux >/dev/null 2>&1 || ! flux version --client 2>/dev/null | grep -q "$FLUX_VERSION"; then
  arch=$(uname -m | sed 's/x86_64/amd64/;s/aarch64/arm64/')
  mkdir -p "$HOME/.local/bin"
  tmp_flux=$(mktemp -d)
  flux_tgz="flux_${FLUX_VERSION}_linux_${arch}.tar.gz"
  curl -sfL "https://github.com/fluxcd/flux2/releases/download/v${FLUX_VERSION}/${flux_tgz}" -o "$tmp_flux/$flux_tgz"
  curl -sfL "https://github.com/fluxcd/flux2/releases/download/v${FLUX_VERSION}/flux_${FLUX_VERSION}_checksums.txt" -o "$tmp_flux/checksums.txt"
  (cd "$tmp_flux" && grep " ${flux_tgz}\$" checksums.txt | sha256sum -c -)
  tar -xz -C "$HOME/.local/bin" -f "$tmp_flux/$flux_tgz" flux
  rm -rf "$tmp_flux"
  export PATH="$HOME/.local/bin:$PATH"
fi
ok "$(flux version --client | head -1)"

# 3. SOPS age key -------------------------------------------------------------
step "SOPS age key"
[[ -r "$AGE_KEY_FILE" ]] || { echo "  AGE_KEY_FILE $AGE_KEY_FILE not readable" >&2; exit 1; }
want=$(sed -nE 's/^ *age: (age1[a-z0-9]+).*/\1/p' .sops.yaml | head -1)
grep -q "public key: $want" "$AGE_KEY_FILE" || { echo "  $AGE_KEY_FILE is not the key for $want (.sops.yaml)" >&2; exit 1; }
kubectl create namespace flux-system --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n flux-system create secret generic sops-age --from-file=age.agekey="$AGE_KEY_FILE" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
ok "flux-system/sops-age in sync with $want"

# 4. Flux controllers + Git auth ----------------------------------------------
step "Flux controllers"
for ns in billing news ai-bridge product-research; do
  kubectl create namespace "$ns" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
done
kubectl apply --server-side --force-conflicts -k "$FLUX_DIR" >/dev/null
kubectl wait --for=condition=Established crd --all --timeout=120s >/dev/null
kubectl -n flux-system rollout status deploy --timeout=300s >/dev/null
ok "controllers running"

if kubectl -n flux-system get secret flux-system >/dev/null 2>&1 && [[ -z "${FLUX_SSH_KEY:-}" ]]; then
  ok "git credentials already present (set FLUX_SSH_KEY to replace them)"
else
  : "${FLUX_SSH_KEY:?first run: set FLUX_SSH_KEY to the deploy key for $GIT_URL}"
  flux create secret git flux-system --url="$GIT_URL" --private-key-file="$FLUX_SSH_KEY" \
    --namespace=flux-system --export | kubectl apply -f - >/dev/null
  ok "git credentials applied"
fi
kubectl apply --server-side -f "$FLUX_DIR/gotk-sync.yaml" >/dev/null
ok "GitRepository + root Kustomization applied"

# 5. Converge -----------------------------------------------------------------
step "reconcile"
flux reconcile source git flux-system --timeout=5m
for ks in flux-system app-data-storage infrastructure infrastructure-config apps billing news ai-bridge product-research; do
  # Freshly created Kustomizations may not exist for a few seconds.
  for _ in $(seq 30); do kubectl -n flux-system get kustomization "$ks" >/dev/null 2>&1 && break; sleep 2; done
  flux reconcile kustomization "$ks" --timeout=20m
done
scripts/health-check.sh --wait 600
