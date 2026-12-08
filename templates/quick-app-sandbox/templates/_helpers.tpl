{{- define "qa.name" -}}{{ .Release.Name | trunc 50 | trimSuffix "-" }}{{- end -}}
{{- define "qa.selector" -}}
app.kubernetes.io/name: {{ include "qa.name" . }}
{{- end -}}
{{- define "qa.labels" -}}
{{ include "qa.selector" . }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
sandbox.homelab.dev/quick-app: "true"
{{- end -}}
