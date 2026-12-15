#!/usr/bin/env bash
# Static validation of the whole repo (run by `just validate` and CI).
#   1. SOPS: every *.sops.yaml is fully encrypted, one Secret per file, no plaintext Secrets
#   2. rotation registry covers every secret key
#   3. kustomize build of every kustomization + kubeconform (strict, CRD schemas)
#   4. helm lint/template of every local chart + kubeconform
#   5. flate: builds every Flux Kustomization and HelmRelease from clusters/prod
#   6. pod security: no pod runs as root or outside PSS "restricted" unless listed
#      in policy/pod-security-exceptions.yaml (scripts/check-pod-security.py)
#   7. shellcheck
# Missing optional tools are reported and skipped locally; CI installs all of them.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -d "$HOME/.local/bin" && ":$PATH:" != *":$HOME/.local/bin:"* ]]; then
  PATH="$HOME/.local/bin:$PATH"
fi

fail=0
section() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
bad() { printf '  ✗ %s\n' "$*"; fail=1; }
have() { command -v "$1" >/dev/null 2>&1 || { printf '  - %s not installed, skipped\n' "$1"; [[ -z "${CI:-}" ]] || fail=1; return 1; }; }

KUBECONFORM_ARGS=(
  -strict -summary -output text
  -kubernetes-version "${KUBE_VERSION:-1.35.0}"
  -schema-location default
  # Vendored schemas for CRDs missing from the catalog (scripts/gen-crd-schemas.py)
  -schema-location 'schemas/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'
  -schema-location 'https://raw.githubusercontent.com/datreeio/CRDs-catalog/main/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json'
  # SOPS-encrypted Secrets carry a top-level `sops:` key that strict mode rejects.
  # HelmChartConfig is a k3s built-in CRD with no published schema.
  -skip "Secret,HelmChartConfig"
)

section "SOPS encryption"
while IFS= read -r f; do
  python3 - "$f" <<'PY' || fail=1
import sys, yaml
path = sys.argv[1]
docs = [d for d in yaml.safe_load_all(open(path)) if d is not None]
errs = []
if len(docs) != 1:
    errs.append(f"{len(docs)} documents; keep one Secret per file")
for d in docs:
    if "sops" not in d or "mac" not in d.get("sops", {}):
        errs.append("no sops metadata (file is not encrypted)")
    for sec in ("data", "stringData"):
        for k, v in (d.get(sec) or {}).items():
            if not str(v).startswith("ENC["):
                errs.append(f"{sec}.{k} is plaintext")
for e in errs:
    print(f"  ✗ {path}: {e}")
sys.exit(1 if errs else 0)
PY
done < <(git ls-files --cached --others --exclude-standard '*.sops.yaml' | grep -v '^\.sops\.yaml$')
# A Secret anywhere else is a plaintext leak (chart templates are rendered from values).
while IFS= read -r f; do
  if grep -qE '^kind:\s*Secret\s*$' "$f"; then bad "$f: plaintext kind: Secret (encrypt it as *.sops.yaml)"; fi
done < <(git ls-files --cached --others --exclude-standard 'apps/*.yaml' 'infrastructure/*.yaml' 'clusters/*.yaml' | grep -v '\.sops\.yaml$')
if [[ -n "${SOPS_AGE_KEY:-}${SOPS_AGE_KEY_FILE:-}" ]] || [[ -r "$HOME/.config/sops/age/keys.txt" ]]; then
  while IFS= read -r f; do sops decrypt "$f" >/dev/null 2>&1 || bad "$f: does not decrypt (MAC mismatch / wrong key)"; done \
    < <(git ls-files --cached --others --exclude-standard '*.sops.yaml' | grep -v '^\.sops\.yaml$')
  echo "  decryption + MAC verified"
fi
[[ $fail == 0 ]] && echo "  ✓ all secrets encrypted"

section "Rotation registry"
python3 scripts/rotate.py check || fail=1

section "kustomize build + kubeconform"
if have kustomize && have kubeconform; then
  while IFS= read -r k; do
    d=$(dirname "$k")
    out=$(kustomize build "$d" 2>&1) || { bad "$d: kustomize build failed"; echo "$out" | sed 's/^/      /'; continue; }
    if ! res=$(kubeconform "${KUBECONFORM_ARGS[@]}" <<<"$out" 2>&1); then bad "$d"; echo "$res" | grep -v '^Summary' | sed 's/^/      /'; else echo "  ✓ $d"; fi
  done < <(find apps infrastructure clusters -name kustomization.yaml -not -path '*/flux-system/*' | sort)
  # Directories Flux builds without a kustomization.yaml
  if kubeconform "${KUBECONFORM_ARGS[@]}" clusters/prod/*.yaml >/dev/null; then echo "  ✓ clusters/prod"; else bad "clusters/prod"; fi
fi

section "local Helm charts (linted + rendered with the values of the HelmRelease using them)"
if have helm && have kubeconform && have yq; then
  tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  for c in charts/*/ templates/*/; do
    name=$(basename "$c")
    hr=$(grep -rlE "chart: \./(charts|templates)/${name}\s*$" apps 2>/dev/null | head -1 || true)
    args=()
    if [[ -n "$hr" ]]; then
      yq "select(.kind == \"HelmRelease\") | .spec.values // {}" "$hr" > "$tmp/$name.yaml"
      args=(-f "$tmp/$name.yaml")
    elif [[ -f "$c/ci/lint-values.yaml" ]]; then
      args=(-f "$c/ci/lint-values.yaml")
    fi
    if ! out=$(helm lint --quiet "$c" "${args[@]}" 2>&1); then bad "helm lint $c"; sed 's/^/      /' <<<"$out"; continue; fi
    if ! out=$(helm template "$name" "$c" "${args[@]}" 2>&1 | kubeconform "${KUBECONFORM_ARGS[@]}" 2>&1); then
      bad "kubeconform $c"; grep -v '^Summary' <<<"$out" | sed 's/^/      /'; continue
    fi
    echo "  ✓ $c${hr:+ (values: $hr)}"
  done
fi

section "flate (every Flux Kustomization + HelmRelease, charts rendered)"
if have flate; then
  flate test --path clusters/prod --kube-version "${KUBE_VERSION:-1.35.0}" --no-progress || bad "flate test"
fi

section "Pod security (no root unless excepted in policy/pod-security-exceptions.yaml)"
if have flate; then
  rendered=$(mktemp)
  if flate build all --path clusters/prod --kube-version "${KUBE_VERSION:-1.35.0}" --skip-kinds Secret,CustomResourceDefinition --no-progress > "$rendered" 2>/dev/null; then
    python3 scripts/check-pod-security.py "$rendered" || bad "pod security"
  else
    bad "flate build all failed (see the flate test output above)"
  fi
  rm -f "$rendered"
fi

section "shellcheck"
if have shellcheck; then
  if shellcheck -x scripts/*.sh; then echo "  ✓ scripts"; else bad "shellcheck"; fi
fi

echo
if [[ $fail == 0 ]]; then echo "✓ validation passed"; else echo "✗ validation failed"; exit 1; fi
