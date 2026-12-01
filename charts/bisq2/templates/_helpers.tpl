{{/*
Expand the chart name.
*/}}
{{- define "bisq2-node.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a fully qualified app name.
*/}}
{{- define "bisq2-node.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- $name := default .Chart.Name .Values.nameOverride }}
{{- if contains $name .Release.Name }}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}
{{- end }}

{{/*
Chart label.
*/}}
{{- define "bisq2-node.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Common labels.
*/}}
{{- define "bisq2-node.labels" -}}
helm.sh/chart: {{ include "bisq2-node.chart" . }}
{{ include "bisq2-node.selectorLabels" . }}
{{- if .Chart.AppVersion }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
{{- end }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{/*
Selector labels.
*/}}
{{- define "bisq2-node.selectorLabels" -}}
app.kubernetes.io/name: {{ include "bisq2-node.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
Server image reference.
*/}}
{{- define "bisq2-node.serverImage" -}}
{{ .Values.image.server.repository }}:{{ .Values.image.server.tag }}@{{ .Values.image.server.digest }}
{{- end }}

{{/*
Web image reference.
*/}}
{{- define "bisq2-node.webImage" -}}
{{ .Values.image.web.repository }}:{{ .Values.image.web.tag }}@{{ .Values.image.web.digest }}
{{- end }}

