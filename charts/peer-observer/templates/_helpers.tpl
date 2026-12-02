{{- define "peer-observer.name" -}}
{{- .Chart.Name -}}
{{- end -}}

{{- define "peer-observer.fullname" -}}
{{- .Release.Name -}}-{{- .Chart.Name -}}
{{- end -}}

{{- define "peer-observer.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "peer-observer.labels" -}}
helm.sh/chart: {{ include "peer-observer.chart" . }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "peer-observer.selectorLabels" -}}
app.kubernetes.io/name: {{ include "peer-observer.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end -}}

{{- define "peer-observer.natsHost" -}}
{{- printf "%s-nats" (include "peer-observer.fullname" .) -}}
{{- end -}}

{{- define "peer-observer.natsAddress" -}}
{{- printf "%s:%d" (include "peer-observer.natsHost" .) (.Values.nats.port | int) -}}
{{- end -}}

{{- define "peer-observer.bitcoindSecretName" -}}
{{- if .Values.bitcoind.existingSecret -}}
{{- .Values.bitcoind.existingSecret -}}
{{- else -}}
{{- printf "%s-bitcoind" (include "peer-observer.fullname" .) -}}
{{- end -}}
{{- end -}}
