#!/usr/bin/env bash
# Expose agentgateway on http://127.0.0.1:8080 (documented approach for kind).
set -euo pipefail
exec kubectl --context kind-botabot-lab -n agentgateway-system port-forward deployment/agentgateway-proxy 8080:80
