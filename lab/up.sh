#!/usr/bin/env bash
# Bring up the Botabot lab: kind + agentgateway (Entra JWT) + kagent 0.x.
# Prereqs: Docker running; `cd lab/tofu && tofu apply` done; ANTHROPIC_API_KEY set.
# Run inside `nix develop .#lab`.
set -euo pipefail
cd "$(dirname "$0")"

CLUSTER=botabot-lab
GWAPI_VERSION=${GWAPI_VERSION:-1.6.3}
AGW_VERSION=${AGW_VERSION:-v1.7.0}
KAGENT_VERSION=${KAGENT_VERSION:-0.10.6}
KAGENT_MODEL=${KAGENT_MODEL:-claude-haiku-5-5}
LAB_JSON=out/lab.json

say() { printf '\n\033[1;33m==> %s\033[0m\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

for bin in docker kind kubectl helm jq; do command -v "$bin" >/dev/null || die "$bin not found (use: nix develop .#lab)"; done
docker info >/dev/null 2>&1 || die "Docker isn't running (or you're not in the docker group yet)"
[[ -f $LAB_JSON ]] || die "$LAB_JSON missing: run 'az login' then 'cd lab/tofu && tofu init && tofu apply'"
[[ -n ${ANTHROPIC_API_KEY:-} ]] || die "export ANTHROPIC_API_KEY=... (kagent's agents need a model provider)"

say "kind cluster '$CLUSTER'"
if ! kind get clusters | grep -qx "$CLUSTER"; then
  kind create cluster --config kind.yaml
fi
kubectl config use-context "kind-$CLUSTER" >/dev/null

say "Gateway API CRDs v$GWAPI_VERSION"
kubectl apply --server-side -f "https://github.com/kubernetes-sigs/gateway-api/releases/download/v$GWAPI_VERSION/standard-install.yaml" >/dev/null

say "agentgateway $AGW_VERSION"
helm upgrade -i --create-namespace --namespace agentgateway-system \
  --version "$AGW_VERSION" agentgateway-crds oci://cr.agentgateway.dev/charts/agentgateway-crds --wait
helm upgrade -i --namespace agentgateway-system \
  --version "$AGW_VERSION" agentgateway oci://cr.agentgateway.dev/charts/agentgateway --wait

say "kagent $KAGENT_VERSION (k8s-agent only, model $KAGENT_MODEL)"
helm upgrade -i kagent-crds oci://ghcr.io/kagent-dev/kagent/helm/kagent-crds \
  --version "$KAGENT_VERSION" --namespace kagent --create-namespace --wait
# Keep the lab small: only k8s-agent and the tools it needs.
disable=()
for a in argo-rollouts-agent cilium-debug-agent cilium-manager-agent cilium-policy-agent \
         helm-agent istio-agent kgateway-agent observability-agent promql-agent grafana-mcp; do
  disable+=(--set "$a.enabled=false")
done
helm upgrade -i kagent oci://ghcr.io/kagent-dev/kagent/helm/kagent \
  --version "$KAGENT_VERSION" --namespace kagent \
  --set providers.default=anthropic \
  --set providers.anthropic.apiKey="$ANTHROPIC_API_KEY" \
  --set providers.anthropic.model="$KAGENT_MODEL" \
  "${disable[@]}" --wait --timeout 10m

say "Gateway, A2A route, and Entra policy"
kubectl apply -f manifests/gateway.yaml
export ISSUER JWKS_URI GROUP_ID AUDIENCES
ISSUER=$(jq -r .issuer "$LAB_JSON")
JWKS_URI=$(jq -r .jwks_uri "$LAB_JSON")
GROUP_ID=$(jq -r .operators_group_id "$LAB_JSON")
AUDIENCES=$(jq -c '[.agents[].client_id]' "$LAB_JSON")
# shellcheck disable=SC2016  # envsubst takes a literal list of variable names
envsubst '${ISSUER} ${JWKS_URI} ${GROUP_ID} ${AUDIENCES}' < manifests/policy.yaml.tmpl | kubectl apply -f -
kubectl -n agentgateway-system rollout status deploy/agentgateway-proxy --timeout=3m

say "Botabot sign-in config"
# Botabot's config folder (Rust's dirs::config_dir): Application Support on macOS, XDG elsewhere.
if [[ $(uname) == Darwin ]]; then
  dest="$HOME/Library/Application Support/botabot/auth.json"
else
  dest="${XDG_CONFIG_HOME:-$HOME/.config}/botabot/auth.json"
fi
mkdir -p "$(dirname "$dest")"
if [[ -f $dest ]] && ! cmp -s out/botabot-auth.json "$dest"; then
  cp "$dest" "$dest.bak.$(date +%s)"
  echo "backed up existing $dest"
fi
cp out/botabot-auth.json "$dest"
echo "wrote $dest"

cat <<MSG

Lab is up. Next:
  1. lab/forward.sh                 # exposes the gateway on http://127.0.0.1:8080
  2. lab/smoke.sh                   # 401 / 200 checks with curl + az
  3. cargo run → "Sign in with Entra ID" → New session → kagent (A2A)
       URL:   http://127.0.0.1:8080
       Agent: $(jq -r '.agents[].agent' "$LAB_JSON" | head -1)
MSG
