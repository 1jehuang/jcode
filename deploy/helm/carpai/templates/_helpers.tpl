{{/* CarpAI Helm Chart Helpers */}}
{{- define "carpai.name" -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}
{{- end }}

{{- define "carpai.fullname" -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" }}-{{ .Chart.Name }}
{{- end }}

{{- define "carpai.labels" -}}
app.kubernetes.io/name: {{ include "carpai.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{- define "carpai.selectorLabels" -}}
app.kubernetes.io/name: {{ include "carpai.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}
