{{/*
Chart name
*/}}
{{- define "core-lightning.name" -}}
{{- .Chart.Name -}}
{{- end -}}

{{/*
Fullname
*/}}
{{- define "core-lightning.fullname" -}}
{{- .Release.Name -}}-{{- .Chart.Name -}}
{{- end -}}

{{/*
Common labels
*/}}
{{- define "core-lightning.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{/*
Common labels for objects that do not also carry selectorLabels
*/}}
{{- define "core-lightning.standaloneLabels" -}}
{{ include "core-lightning.labels" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/*
Selector labels for a given component (pass dict "root" . "component" "lightningd")
*/}}
{{- define "core-lightning.selectorLabels" -}}
app.kubernetes.io/name: {{ include "core-lightning.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end -}}

{{/*
lightningd service DNS name, reachable by the app container
*/}}
{{- define "core-lightning.lightningdHost" -}}
{{- printf "%s-lightningd" (include "core-lightning.fullname" .) -}}
{{- end -}}

{{/*
tor service DNS name
*/}}
{{- define "core-lightning.torHost" -}}
{{- printf "%s-tor" (include "core-lightning.fullname" .) -}}
{{- end -}}

{{/*
Resolve the bitcoind RPC password secret name (existingSecret or the one we create)
*/}}
{{- define "core-lightning.bitcoindSecretName" -}}
{{- if .Values.bitcoind.existingSecret -}}
{{- .Values.bitcoind.existingSecret -}}
{{- else -}}
{{- printf "%s-bitcoind" (include "core-lightning.fullname" .) -}}
{{- end -}}
{{- end -}}

{{/*
Resolve the tor control password secret name
*/}}
{{- define "core-lightning.torSecretName" -}}
{{- if .Values.tor.existingSecret -}}
{{- .Values.tor.existingSecret -}}
{{- else -}}
{{- printf "%s-tor" (include "core-lightning.fullname" .) -}}
{{- end -}}
{{- end -}}
