#!/usr/bin/env bash
# Keep llama-swap-upstream.ai-bridge pointed at this workstation when DHCP moves it.
# Runs ON THE LLM WORKSTATION (where llama-swap listens), as a systemd user timer.
#
#   scripts/sync-llm-endpoint.sh               push once if the IP changed (or every --refresh s)
#   scripts/sync-llm-endpoint.sh --force       push now even if unchanged
#   scripts/sync-llm-endpoint.sh --status      show what the cluster currently targets
#   scripts/sync-llm-endpoint.sh --install     install + start the systemd user timer (every 15 s)
#   scripts/sync-llm-endpoint.sh --uninstall
#
# Modes (LLM_SYNC_MODE):
#   webhook (default)  HMAC-signed POST to llm-gateway /internal/update-upstream (LAN only).
#                      Needs ~/.config/llm-sync/token (UPSTREAM_SYNC_TOKEN, see docs/07).
#   kubectl            kubectl patch of the EndpointSlice (needs a kubeconfig allowed to patch it).
#
# Settings (env or ~/.config/llm-sync/env):
#   LLAMA_SWAP_PORT=8080              local llama-swap port (must answer /v1/models)
#   LLM_SYNC_HOST=llm-bridge.home.arpa  LAN ingress host of llm-gateway
#   K3S_NODE=k3s.local                mDNS / DNS name of the k3s node, used when
#   K3S_NODE_IP=192.168.8.189         LLM_SYNC_HOST does not resolve (last resort: this IP)
#   LLM_SYNC_IFACE=                   force the interface whose IPv4 is published
#   LLM_SYNC_REFRESH=300              re-push an unchanged IP this often (self-heals drift)
#   LLM_SYNC_URL=                     full gateway base URL, overrides the host logic above
set -euo pipefail

CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/llm-sync"
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/llm-sync"
# shellcheck disable=SC1091
[[ -r "$CONF_DIR/env" ]] && . "$CONF_DIR/env"

LLAMA_SWAP_PORT=${LLAMA_SWAP_PORT:-8080}
LLM_SYNC_MODE=${LLM_SYNC_MODE:-webhook}
LLM_SYNC_HOST=${LLM_SYNC_HOST:-llm-bridge.home.arpa}
K3S_NODE=${K3S_NODE:-k3s.local}
K3S_NODE_IP=${K3S_NODE_IP:-192.168.8.189}
LLM_SYNC_IFACE=${LLM_SYNC_IFACE:-}
LLM_SYNC_REFRESH=${LLM_SYNC_REFRESH:-300}
TOKEN_FILE=${LLM_SYNC_TOKEN_FILE:-$CONF_DIR/token}
NAMESPACE=ai-bridge
SLICE=llama-swap-upstream-workstation

log() { printf '%s llm-sync: %s\n' "$(date -Is)" "$*" >&2; }
die() { log "error: $*"; exit 1; }
usage() { sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

local_ip() {
  if [[ -n "$LLM_SYNC_IFACE" ]]; then
    ip -4 -o addr show dev "$LLM_SYNC_IFACE" scope global | awk '{split($4,a,"/"); print a[1]; exit}'
  else
    # Source address the kernel would use to leave the LAN.
    ip -4 route get 1.1.1.1 2>/dev/null | awk '{for (i=1;i<NF;i++) if ($i=="src") {print $(i+1); exit}}'
  fi
}

# Resolve a name: system resolver (router DNS, /etc/hosts), then mDNS via Avahi.
resolve() {
  local name=$1 addr=""
  addr=$(getent ahostsv4 "$name" 2>/dev/null | awk 'NR==1{print $1}') || true
  if [[ -z "$addr" ]] && command -v avahi-resolve-host-name >/dev/null; then
    addr=$(avahi-resolve-host-name -4 "$name" 2>/dev/null | awk '{print $2}') || true
  fi
  printf '%s' "$addr"
}

# curl args reaching llm-gateway through Traefik even if the ingress name doesn't resolve.
gateway_target() {
  if [[ -n "${LLM_SYNC_URL:-}" ]]; then
    printf '%s' "${LLM_SYNC_URL%/}"
    return
  fi
  if [[ -n "$(resolve "$LLM_SYNC_HOST")" ]]; then
    printf 'http://%s' "$LLM_SYNC_HOST"
    return
  fi
  local node
  node=$(resolve "$K3S_NODE")
  node=${node:-$K3S_NODE_IP}
  # Traefik routes by Host header: keep it, connect to the node address.
  printf 'http://%s --resolve %s:80:%s' "$LLM_SYNC_HOST" "$LLM_SYNC_HOST" "$node"
}

# hex HMAC-SHA256 of stdin with key $1 (openssl, or python3 as a fallback)
hmac_sha256() {
  if command -v openssl >/dev/null; then
    openssl dgst -sha256 -hmac "$1" -r | awk '{print $1}'
  else
    python3 -c 'import hmac,hashlib,sys; print(hmac.new(sys.argv[1].encode(), sys.stdin.buffer.read(), hashlib.sha256).hexdigest())' "$1"
  fi
}

llama_up() { curl -fsS --max-time 3 "http://127.0.0.1:${LLAMA_SWAP_PORT}/v1/models" >/dev/null 2>&1; }

push_webhook() {
  local ip=$1 token body ts sig target extra=()
  [[ -r "$TOKEN_FILE" ]] || die "missing $TOKEN_FILE (see docs/07-product-research-mcp-and-billing.md § 2)"
  token=$(<"$TOKEN_FILE")
  # The gateway still probes ip:port from inside the cluster before switching.
  body=$(printf '{"ip":"%s","port":%d}' "$ip" "$LLAMA_SWAP_PORT")
  ts=$(date +%s)
  sig=$(printf '%s.%s' "$ts" "$body" | hmac_sha256 "$token")
  read -r -a target <<<"$(gateway_target)"
  [[ ${#target[@]} -gt 1 ]] && extra=("${target[@]:1}")
  curl -sS --fail-with-body --max-time 10 "${extra[@]}" -X POST "${target[0]}/internal/update-upstream" \
    -H 'Content-Type: application/json' -H "X-Timestamp: $ts" -H "X-Signature: sha256=$sig" \
    --data "$body"
  echo
}

push_kubectl() {
  local ip=$1
  kubectl -n "$NAMESPACE" patch endpointslice "$SLICE" --type merge -p \
    "{\"endpoints\":[{\"addresses\":[\"$ip\"],\"conditions\":{\"ready\":true}}],\"ports\":[{\"name\":\"http\",\"port\":$LLAMA_SWAP_PORT,\"protocol\":\"TCP\"}]}"
}

status() {
  if [[ "$LLM_SYNC_MODE" == kubectl ]]; then
    kubectl -n "$NAMESPACE" get endpointslice "$SLICE" -o jsonpath='{.endpoints[0].addresses[0]}:{.ports[0].port}{"\n"}'
  else
    local target extra=()
    read -r -a target <<<"$(gateway_target)"
    [[ ${#target[@]} -gt 1 ]] && extra=("${target[@]:1}")
    log "status needs the proxy key or kubectl; local view:"
    echo "local ip: $(local_ip)  llama-swap: $(llama_up && echo up || echo DOWN)  gateway: ${target[0]} ${extra[*]}"
  fi
}

install_units() {
  local unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user" self
  self=$(readlink -f "$0")
  mkdir -p "$unit_dir" "$CONF_DIR"
  chmod 700 "$CONF_DIR"
  cat > "$unit_dir/llm-sync.service" <<UNIT
[Unit]
Description=Publish this workstation's llama-swap address to the k3s ai-bridge
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=$self
UNIT
  cat > "$unit_dir/llm-sync.timer" <<UNIT
[Unit]
Description=Check the LAN IP for llama-swap every 15 s

[Timer]
OnBootSec=15s
OnUnitActiveSec=15s
AccuracySec=2s

[Install]
WantedBy=timers.target
UNIT
  systemctl --user daemon-reload
  systemctl --user enable --now llm-sync.timer
  # Keep running when logged out.
  loginctl enable-linger "$USER" 2>/dev/null || log "run 'sudo loginctl enable-linger $USER' to keep the timer running after logout"
  [[ -r "$TOKEN_FILE" ]] || log "now store the token: (umask 077; cat > $TOKEN_FILE)   # see docs/07 § 2"
  log "installed: systemctl --user status llm-sync.timer ; journalctl --user -u llm-sync -f"
}

uninstall_units() {
  systemctl --user disable --now llm-sync.timer 2>/dev/null || true
  rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/llm-sync."{service,timer}
  systemctl --user daemon-reload
  log "removed"
}

main() {
  local force=false
  case "${1:-}" in
    "") ;;
    --force) force=true ;;
    --status) status; return ;;
    --install) install_units; return ;;
    --uninstall) uninstall_units; return ;;
    -h|--help) usage ;;
    *) usage 1 ;;
  esac
  for bin in ip curl awk; do command -v "$bin" >/dev/null || die "$bin not found"; done
  [[ "$LLM_SYNC_MODE" != webhook ]] || command -v openssl >/dev/null || command -v python3 >/dev/null || die "need openssl or python3 for the HMAC"

  local ip last="" last_ts=0 now
  ip=$(local_ip)
  [[ "$ip" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "could not determine the LAN IPv4 (set LLM_SYNC_IFACE)"
  if ! llama_up; then
    log "llama-swap not answering on :$LLAMA_SWAP_PORT; not publishing $ip"
    exit 0
  fi
  mkdir -p "$STATE_DIR"
  if [[ -r "$STATE_DIR/last" ]]; then read -r last last_ts <"$STATE_DIR/last" || true; fi
  now=$(date +%s)
  if [[ $force == false && "$last" == "$ip:$LLAMA_SWAP_PORT" ]] && (( now - ${last_ts:-0} < LLM_SYNC_REFRESH )); then
    exit 0
  fi
  log "publishing $ip:$LLAMA_SWAP_PORT (previous: ${last:-none}, mode $LLM_SYNC_MODE)"
  if [[ "$LLM_SYNC_MODE" == kubectl ]]; then push_kubectl "$ip"; else push_webhook "$ip"; fi
  printf '%s %s\n' "$ip:$LLAMA_SWAP_PORT" "$now" >"$STATE_DIR/last"
}

main "$@"
