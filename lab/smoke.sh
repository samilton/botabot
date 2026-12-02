#!/usr/bin/env bash
# Prove the gateway enforces Entra: no token → 401, operator token → 200.
# Tokens come from the Azure CLI (pre-authorized on the agent API by lab/tofu).
# For the 403 case: `az login` as the outsider user (tofu output outsider_upn), rerun.
set -euo pipefail
cd "$(dirname "$0")"
GW=${GW:-http://127.0.0.1:8080}
agent=$(jq -r '.agents | to_entries[0].value.agent' out/lab.json)
scope=$(jq -r '.agents | to_entries[0].value.scope' out/lab.json)
card="$GW/api/a2a/$agent/.well-known/agent.json"

# Decode a JWT payload (base64url, unpadded).
claims() {
  local p; p=$(cut -d. -f2 <<<"$1" | tr '_-' '/+')
  while (( ${#p} % 4 )); do p+="="; done
  base64 -d <<<"$p" 2>/dev/null
}

check() { # name expected-status curl-args...
  local name=$1 want=$2; shift 2
  local got; got=$(curl -s -o /tmp/botabot-smoke.$$ -w '%{http_code}' "$@" "$card")
  if [[ $got == "$want" ]]; then printf '  \033[32mok\033[0m   %-28s %s\n' "$name" "$got"
  else printf '  \033[31mFAIL\033[0m %-28s got %s, want %s: %s\n' "$name" "$got" "$want" "$(head -c 200 /tmp/botabot-smoke.$$)"; fi
  rm -f /tmp/botabot-smoke.$$
}

echo "agent card: $card"
check "no token" 401
check "garbage token" 401 -H "Authorization: Bearer not.a.jwt"
token=$(az account get-access-token --scope "$scope" --query accessToken -o tsv)
who=$(claims "$token" | jq -r '.preferred_username // .upn // "?"')
group=$(jq -r .operators_group_id out/lab.json)
expected=403
if claims "$token" | jq -e --arg g "$group" '(.groups // []) | index($g) != null' >/dev/null; then
  expected=200
fi
check "Entra token ($who)" "$expected" -H "Authorization: Bearer $token"
