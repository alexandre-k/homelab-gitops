#!/usr/bin/env bash
# ONE-TIME migration: hand existing tunnel CNAMEs over to external-dns.
#
# CNAMEs created earlier with `cloudflared tunnel route dns` have no external-dns
# ownership TXT record, so external-dns refuses to touch them (and therefore
# can neither update nor prune them). This deletes each CNAME that (a) points at
# the tunnel and (b) is listed in apps/cloudflare/helmrelease.yaml; external-dns
# recreates it with ownership within ~1 minute. Expect a ~1 minute blip per host.
#
# Usage: CLOUDFLARE_API_TOKEN=... scripts/cf-adopt-dns.sh [--yes]
set -euo pipefail

: "${CLOUDFLARE_API_TOKEN:?set CLOUDFLARE_API_TOKEN (Zone:Read + DNS:Edit)}"
hr="$(dirname "$0")/../apps/cloudflare/helmrelease.yaml"
api=https://api.cloudflare.com/client/v4
auth=(-H "Authorization: Bearer ${CLOUDFLARE_API_TOKEN}" -H "Content-Type: application/json")

zone=$(yq -r '.spec.values.dns.zone' "$hr")
tunnel=$(yq -r '.spec.values.tunnel.id' "$hr")
mapfile -t hosts < <(yq -r '.spec.values.routes[] | select(.dns != false) | .hostname' "$hr")

zone_id=$(curl -fsS "${auth[@]}" "$api/zones?name=${zone}" | jq -r '.result[0].id')
[[ "$zone_id" != null ]] || { echo "zone $zone not found"; exit 1; }

records=$(curl -fsS "${auth[@]}" "$api/zones/${zone_id}/dns_records?type=CNAME&per_page=500")
txt=$(curl -fsS "${auth[@]}" "$api/zones/${zone_id}/dns_records?type=TXT&per_page=500")

for h in "${hosts[@]}"; do
  id=$(jq -r --arg h "$h" --arg t "${tunnel}.cfargotunnel.com" \
    '.result[] | select(.name == $h and .content == $t) | .id' <<<"$records")
  [[ -n "$id" ]] || { echo "· $h: no legacy CNAME (external-dns will create it)"; continue; }
  if jq -e --arg h "$h" '.result[] | select((.name | endswith($h)) and (.content | contains("heritage=external-dns")))' <<<"$txt" >/dev/null; then
    echo "· $h: already owned by external-dns"; continue
  fi
  if [[ "${1:-}" != "--yes" ]]; then
    read -r -p "delete legacy CNAME $h so external-dns can adopt it? [y/N] " ans
    [[ "$ans" == [yY] ]] || continue
  fi
  curl -fsS -X DELETE "${auth[@]}" "$api/zones/${zone_id}/dns_records/${id}" >/dev/null
  echo "✓ $h: legacy CNAME deleted; external-dns will recreate it"
done
