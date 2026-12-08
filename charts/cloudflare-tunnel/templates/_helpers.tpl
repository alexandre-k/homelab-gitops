{{- define "cft.name" -}}{{ .Release.Name | trunc 63 | trimSuffix "-" }}{{- end -}}

{{- define "cft.labels" -}}
app.kubernetes.io/name: cloudflare-tunnel
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end -}}

{{- define "cft.selector" -}}
app.kubernetes.io/name: cloudflare-tunnel
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/* Fail early on a broken route list: nothing half-applied reaches the cluster. */}}
{{- define "cft.validate" -}}
{{- if not .Values.tunnel.id }}{{ fail "tunnel.id is required" }}{{ end }}
{{- if and .Values.dns.enabled (not .Values.dns.zone) }}{{ fail "dns.zone is required when dns.enabled" }}{{ end }}
{{- $seen := dict }}
{{- range .Values.routes }}
  {{- if not .hostname }}{{ fail "every route needs a hostname" }}{{ end }}
  {{- if not .service }}{{ fail (printf "route %s has no service" .hostname) }}{{ end }}
  {{- if hasKey $seen .hostname }}{{ fail (printf "duplicate route hostname %s" .hostname) }}{{ end }}
  {{- $_ := set $seen .hostname true }}
  {{- if eq (toString .edge) "true" }}
    {{- if not (regexMatch "^https?://[a-z0-9-]+\\.[a-z0-9-]+\\.svc(\\.cluster\\.local)?:[0-9]+$" .service) }}
      {{- fail (printf "edge route %s: service must look like http://<svc>.<ns>.svc.cluster.local:<port>" .hostname) }}
    {{- end }}
  {{- end }}
  {{- if and $.Values.dns.enabled (ne (default true .dns | toString) "false") }}
    {{- if not (or (eq .hostname $.Values.dns.zone) (hasSuffix (printf ".%s" $.Values.dns.zone) .hostname)) }}
      {{- fail (printf "route %s is outside dns.zone %s" .hostname $.Values.dns.zone) }}
    {{- end }}
  {{- end }}
{{- end }}
{{- end -}}
