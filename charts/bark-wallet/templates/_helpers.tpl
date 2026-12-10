{{/*
Expand the chart name.
*/}}
{{- define "bark-wallet.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a fully qualified application name.
*/}}
{{- define "bark-wallet.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name (include "bark-wallet.name" .) | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}

{{/*
Chart labels.
*/}}
{{- define "bark-wallet.labels" -}}
helm.sh/chart: {{ .Chart.Name }}-{{ .Chart.Version | replace "+" "_" }}
app.kubernetes.io/name: {{ include "bark-wallet.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{/*
Selector labels.
*/}}
{{- define "bark-wallet.selectorLabels" -}}
app.kubernetes.io/name: {{ include "bark-wallet.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{/*
Service account name.
*/}}
{{- define "bark-wallet.serviceAccountName" -}}
{{- if .Values.serviceAccount.create }}
{{- default (include "bark-wallet.fullname" .) .Values.serviceAccount.name }}
{{- else }}
{{- default "default" .Values.serviceAccount.name }}
{{- end }}
{{- end }}

{{/*
Image reference with digest pinning.
*/}}
{{- define "bark-wallet.image" -}}
{{- $image := .image -}}
{{- if $image.digest -}}
{{ printf "%s:%s@%s" $image.repository $image.tag $image.digest }}
{{- else -}}
{{ printf "%s:%s" $image.repository $image.tag }}
{{- end -}}
{{- end }}


{{/*
Pod securityContext: non-root as the given uid/gid, RuntimeDefault seccomp,
merged over .Values.podSecurityContext. Call with (dict "uid" N "ctx" .).
*/}}
{{- define "bark-wallet.podSecurityContext" -}}
{{- $base := dict "runAsNonRoot" true "runAsUser" .uid "runAsGroup" .uid "fsGroup" .uid "seccompProfile" (dict "type" "RuntimeDefault") -}}
{{- toYaml (merge (deepCopy (.ctx.Values.podSecurityContext | default dict)) $base) }}
{{- end }}

{{/*
Container securityContext (Pod Security "restricted"), merged over .Values.securityContext.
*/}}
{{- define "bark-wallet.containerSecurityContext" -}}
{{- $base := dict "allowPrivilegeEscalation" false "capabilities" (dict "drop" (list "ALL")) -}}
{{- toYaml (merge (deepCopy (.Values.securityContext | default dict)) $base) }}
{{- end }}
