{{/* Names and labels. */}}
{{- define "consolidator.name" -}}
{{- .Chart.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "consolidator.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "consolidator.selectorLabels" -}}
app.kubernetes.io/name: {{ include "consolidator.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "consolidator.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{ include "consolidator.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "consolidator.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "consolidator.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- required "serviceAccount.name is required when serviceAccount.create is false" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{/* Paths the image and the probe share. The heartbeat lives under /tmp, the one writable place. */}}
{{- define "consolidator.heartbeatPath" -}}/tmp/consolidator-heartbeat{{- end -}}
{{- define "consolidator.python" -}}/app/.venv/bin/python{{- end -}}
{{- define "consolidator.secretDir" -}}/var/run/secrets/consolidator{{- end -}}

{{/* A setting from .Values.env as a trimmed string; "" when unset or null. */}}
{{- define "consolidator.setting" -}}
{{- $v := index .root.Values.env .name -}}
{{- if not (kindIs "invalid" $v) -}}{{- toString $v | trim -}}{{- end -}}
{{- end -}}

{{/*
The agent token files, as a list of {loop, var, ref}: one per secret given. A loop's own token
wins over the shared one in the process (CONSOLIDATOR_<LOOP>_TOKEN_FILE).
*/}}
{{- define "consolidator.tokenFiles" -}}
{{- $out := list -}}
{{- range $item := list (list "remote" "CRYSTALLINE_REMOTE_TOKEN_FILE" "remoteToken") (list "reflect" "CONSOLIDATOR_REFLECT_TOKEN_FILE" "reflectToken") (list "evolve" "CONSOLIDATOR_EVOLVE_TOKEN_FILE" "evolveToken") -}}
{{- $ref := index $.Values.secrets (index $item 2) | default dict -}}
{{- if $ref.name -}}
{{- $out = append $out (dict "dir" (index $item 0) "var" (index $item 1) "ref" $ref) -}}
{{- end -}}
{{- end -}}
{{- toJson $out -}}
{{- end -}}

{{/*
Every check of the values, collected, so one render names every missing or bad key at once.
No egress peer has a default: the Crystalline peer and one Bedrock route must be set.
*/}}
{{- define "consolidator.validate" -}}
{{- $errors := list -}}
{{- $env := .Values.env | default dict -}}
{{- range $name := list "CRYSTALLINE_REMOTE_URL" "AWS_REGION" -}}
{{- if not (include "consolidator.setting" (dict "root" $ "name" $name)) -}}
{{- $errors = append $errors (printf "env.%s is required" $name) -}}
{{- end -}}
{{- end -}}
{{- range $name := list "CRYSTALLINE_REMOTE_TOKEN" "CRYSTALLINE_REMOTE_TOKEN_FILE" "CONSOLIDATOR_REFLECT_TOKEN" "CONSOLIDATOR_REFLECT_TOKEN_FILE" "CONSOLIDATOR_EVOLVE_TOKEN" "CONSOLIDATOR_EVOLVE_TOKEN_FILE" "AWS_BEARER_TOKEN_BEDROCK" "AWS_ACCESS_KEY_ID" "AWS_SECRET_ACCESS_KEY" "AWS_SESSION_TOKEN" -}}
{{- if hasKey $env $name -}}
{{- $errors = append $errors (printf "env.%s must not be set: give credentials by reference in secrets.* (an existing Secret's name and key)" $name) -}}
{{- end -}}
{{- end -}}
{{- if hasKey $env "CONSOLIDATOR_HEARTBEAT_PATH" -}}
{{- $errors = append $errors "env.CONSOLIDATOR_HEARTBEAT_PATH is set by the chart (the liveness probe reads it); remove it" -}}
{{- end -}}
{{- $sa := .Values.serviceAccount | default dict -}}
{{- if and (not $sa.create) (not $sa.name) -}}
{{- $errors = append $errors "serviceAccount.name is required when serviceAccount.create is false" -}}
{{- end -}}
{{- $secrets := .Values.secrets | default dict -}}
{{- range $key := list "remoteToken" "reflectToken" "evolveToken" "bedrockApiKey" -}}
{{- $ref := index $secrets $key | default dict -}}
{{- if and (or $ref.name $ref.key) (not (and $ref.name $ref.key)) -}}
{{- $errors = append $errors (printf "secrets.%s needs both name and key" $key) -}}
{{- end -}}
{{- end -}}
{{- /* The process: reflect defaults to @due and "" is off; evolve defaults to off. */ -}}
{{- $reflectOn := or (not (hasKey $env "CONSOLIDATOR_REFLECT_SCHEDULE")) (include "consolidator.setting" (dict "root" . "name" "CONSOLIDATOR_REFLECT_SCHEDULE")) (kindIs "invalid" (index $env "CONSOLIDATOR_REFLECT_SCHEDULE")) -}}
{{- $evolveOn := include "consolidator.setting" (dict "root" . "name" "CONSOLIDATOR_EVOLVE_SCHEDULE") -}}
{{- $sharedModel := include "consolidator.setting" (dict "root" . "name" "CONSOLIDATOR_MODEL_ID") -}}
{{- range $loop, $on := dict "REFLECT" $reflectOn "EVOLVE" $evolveOn -}}
{{- if and $on (not $sharedModel) (not (include "consolidator.setting" (dict "root" $ "name" (printf "CONSOLIDATOR_%s_MODEL_ID" $loop)))) -}}
{{- $errors = append $errors (printf "env.CONSOLIDATOR_MODEL_ID (or CONSOLIDATOR_%s_MODEL_ID) is required: the %s loop is on" $loop (lower $loop)) -}}
{{- end -}}
{{- end -}}
{{- $shared := (index $secrets "remoteToken" | default dict).name -}}
{{- $needShared := or (and $reflectOn (not (index $secrets "reflectToken" | default dict).name)) (and $evolveOn (not (index $secrets "evolveToken" | default dict).name)) -}}
{{- if and $needShared (not $shared) -}}
{{- $errors = append $errors "secrets.remoteToken (name and key) is required unless every enabled loop has its own token (secrets.reflectToken, secrets.evolveToken)" -}}
{{- end -}}
{{- $net := .Values.network | default dict -}}
{{- $c := $net.crystalline | default dict -}}
{{- if not (or $c.podSelector $c.cidrs) -}}
{{- $errors = append $errors "network.crystalline needs the Crystalline server as podSelector (with namespaceSelector for another namespace) or as cidrs" -}}
{{- end -}}
{{- if and $c.namespaceSelector (not $c.podSelector) -}}
{{- $errors = append $errors "network.crystalline.namespaceSelector needs network.crystalline.podSelector (it only narrows a pod selector; cidrs are not scoped by namespace)" -}}
{{- end -}}
{{- if not $c.port -}}
{{- $errors = append $errors "network.crystalline.port is required" -}}
{{- end -}}
{{- $dns := $net.dns | default dict -}}
{{- if not (and $dns.namespace $dns.podSelector) -}}
{{- $errors = append $errors "network.dns needs namespace and podSelector (the cluster DNS pods)" -}}
{{- end -}}
{{- $cilium := ($net.cilium | default dict).enabled -}}
{{- if not (or ($net.bedrock | default dict).endpointCidrs $cilium) -}}
{{- $errors = append $errors "network.bedrock.endpointCidrs (the Bedrock runtime VPC endpoint's CIDRs) is required, or network.cilium.enabled for a route by host name" -}}
{{- end -}}
{{- /*
What the AWS credentials need. A Bedrock API key needs none. Otherwise the SDK tries web
identity (IRSA) before the Pod Identity agent, so: IRSA needs STS (its VPC endpoint, or
sts.<region> through Cilium); Pod Identity needs its agent at 169.254.170.23:80, which Cilium's
host names do not open.
*/ -}}
{{- $apiKey := ($secrets.bedrockApiKey | default dict).name -}}
{{- $sts := or ($net.sts | default dict).endpointCidrs $cilium -}}
{{- $irsa := hasKey ((.Values.serviceAccount | default dict).annotations | default dict) "eks.amazonaws.com/role-arn" -}}
{{- if not $apiKey -}}
{{- if and $irsa (not $sts) -}}
{{- $errors = append $errors "serviceAccount.annotations names eks.amazonaws.com/role-arn (IRSA), which needs STS: set network.sts.endpointCidrs (the STS VPC endpoint) or network.cilium.enabled (sts.<region> by host name), or give secrets.bedrockApiKey" -}}
{{- else if not (or $sts $net.podIdentity) -}}
{{- $errors = append $errors "a credential route for Bedrock is required: secrets.bedrockApiKey (an API key, no AWS role), network.podIdentity (EKS Pod Identity), or for IRSA network.sts.endpointCidrs (the STS VPC endpoint) or network.cilium.enabled (sts.<region> by host name). network.cilium.enabled covers IRSA's STS by host name; it does not cover Pod Identity: set network.podIdentity too" -}}
{{- end -}}
{{- end -}}
{{- $limits := (.Values.resources | default dict).limits | default dict -}}
{{- range $name := list "memory" "cpu" -}}
{{- $v := index $limits $name -}}
{{- if or (kindIs "invalid" $v) (not (toString $v | trim)) -}}
{{- $errors = append $errors (printf "resources.limits.%s is required (the chart's default is a starting point; see values.yaml)" $name) -}}
{{- end -}}
{{- end -}}
{{- if $errors -}}
{{- fail (printf "\n- %s" (join "\n- " $errors)) -}}
{{- end -}}
{{- end -}}
