{{/*
Expand the name of the chart.
*/}}
{{- define "carpai.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" }}
{{- end }}

{{/*
Create a default fully qualified app name.
*/}}
{{- define "carpai.fullname" -}}
{{- if .Values.fullnameOverride }}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name (include "carpai.name" .) | trunc 63 | trimSuffix "-" }}
{{- end }}
{{- end }}

{{/*
Common labels
*/}}
{{- define "carpai.labels" -}}
helm.sh/chart: {{ include "carpai.name" . }}-{{ .Chart.Version | replace "+" "_" }}
app.kubernetes.io/name: {{ include "carpai.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/part-of: carpai
{{- end }}

{{/*
Selector labels
*/}}
{{- define "carpai.selectorLabels" -}}
app.kubernetes.io/name: {{ include "carpai.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/part-of: carpai
{{- end }}

{{/*
ServiceAccount name
*/}}
{{- define "carpai.serviceAccountName" -}}
{{ include "carpai.fullname" . }}-sa
{{- end }}
