# Lab cluster: kagent 1.0 with keyless model access and agent identity

What runs on the lab VM (`lab/vm.sh`), on top of kind with kagent 1.0.1, Agent Substrate and
agentgateway v1.8:

| File | What it adds |
|---|---|
| `anthropic-wif.yaml` | Model access with no API key: a refresher swaps a Kubernetes service-account token for a short-lived Anthropic token (Workload Identity Federation) and keeps it in a Secret for agentgateway. |
| `llm-gateway.yaml` | The `llm` agentgateway: Anthropic's API in its native format, authenticated with the WIF token. kagent's model configs point here and hold only a placeholder key. |
| `k8s-helper.yaml` | A kagent-runtime agent that answers questions about the cluster (label `botabot.dev/kind=operations`). |
| `coder.yaml` | A coding agent: Claude Code on the `claude-default` harness, in a gVisor sandbox (label `botabot.dev/kind=coding`). |
| `whoami-mcp.yaml` | An MCP server whose tools answer according to the calling agent's verified identity. |

Apply in that order. `anthropic-wif.yaml` needs the IDs from your Claude Console loaded first (below).

## Model access without a key (Anthropic WIF)

In the Claude Console, under Workload identity:

1. **Issuer:** the cluster's service-account issuer, `https://kubernetes.default.svc.cluster.local`,
   with its JWKS pasted inline (`kubectl get --raw /openid/v1/jwks`). Inline keys mean the
   issuer needn't be public.
2. **Service account** for the cluster, with access to the workspace it should bill.
3. **Rule:** subject `system:serviceaccount:agentgateway-system:anthropic-wif`, audience
   `https://api.anthropic.com`, targeting that service account.

Put the organization, rule, service account and workspace IDs in `lab/out/anthropic-wif.env`
(git-ignored; they aren't secrets, but they identify your Anthropic account) and load them before
applying `anthropic-wif.yaml`:

```sh
cat > lab/out/anthropic-wif.env <<'EOF'
ANTHROPIC_ORGANIZATION_ID=<organization id>
ANTHROPIC_FEDERATION_RULE_ID=fdrl_...
ANTHROPIC_SERVICE_ACCOUNT_ID=svac_...
ANTHROPIC_WORKSPACE_ID=wrkspc_...
EOF
kubectl -n agentgateway-system create configmap anthropic-wif \
  --from-env-file=lab/out/anthropic-wif.env --dry-run=client -o yaml | kubectl apply -f -
```

If the exchange fails, the Console's *Authentication events* tab says why (a subject typo shows
up as `match_subject_prefix`).

## The whoami image

`whoami-mcp` uses Python plus `grpcurl`, built on the VM and loaded into kind:

```sh
mkdir -p ~/whoami-img && cd ~/whoami-img
cat > Dockerfile <<'EOF'
FROM fullstorydev/grpcurl:v1.9.3-alpine AS grpcurl
FROM python:3.13-alpine
COPY --from=grpcurl /bin/grpcurl /usr/local/bin/grpcurl
EOF
docker build -t botabot/whoami-mcp:0.2 . && kind load docker-image botabot/whoami-mcp:0.2 --name botabot-lab
```

## How agent identity works here

Every running agent session is a Substrate *actor* with its own identity. A `RemoteMCPServer`
with `actorJwt` makes Substrate's egress gateway attach that session's signed token (ES256,
issuer `https://idp.ate-system.svc`) to each call. The agent holds only a placeholder; it cannot
read, copy or forge the token.

The token names the session (`sub: actor/kagent/session-…`), not the agent. The receiving server
passes it to kagent's `AgentIdentityService/ResolveAgentIdentity`, which checks the signature and
the session binding, and answers with the Agent's namespace, name and labels (read live), the
session id, and the exact config revision the session runs.

## Demo: same tool, two agents, different answers

Open Botabot with the tunnel up (`lab/vm.sh tunnel`), and in New Session pick the kagent
backend and both agents, `kagent/coder` and `kagent/k8s-helper`. Keep a terminal on the VM with
the audit log running:

```sh
kubectl -n kagent logs -f deploy/whoami-mcp
```

1. **Every agent has an identity.** Ask both sessions:
   *"Call your whoami tool and tell me in two lines who the tools think you are."*
   Each gets its own verified identity: `kagent/coder` or `kagent/k8s-helper`, its labels, its
   session.

2. **The tool decides by identity.** Ask both:
   *"Request deploy approval for the checkout service (reason: fixes the cart total bug)."*
   `coder` is approved with an approval id; `k8s-helper` is denied, and the denial names it.
   The decision comes from the verified identity, not from anything the agent says.

3. **Policy changes live.** In the terminal:
   ```sh
   kubectl -n kagent label agent k8s-helper botabot.dev/kind=coding --overwrite
   ```
   Ask `k8s-helper` again: approved. Put it back and ask once more: denied. No restarts, no keys
   rotated.
   ```sh
   kubectl -n kagent label agent k8s-helper botabot.dev/kind=operations --overwrite
   ```

4. **Identity can't be faked.** Send a hand-made token claiming to be an admin agent, from any
   pod:
   ```sh
   kubectl run forge-test -n kagent --rm -i --restart=Never --image=curlimages/curl:8.10.1 -q -- \
     -sS http://whoami-mcp.kagent.svc.cluster.local:8080/mcp -H 'content-type: application/json' \
     -H 'Authorization: Bearer eyJhbGciOiJFUzI1NiIsImtpZCI6IjEifQ.eyJpc3MiOiJodHRwczovL2lkcC5hdGUtc3lzdGVtLnN2YyIsInN1YiI6ImFjdG9yL2thZ2VudC9hZG1pbiIsImF1ZCI6WyJrYWdlbnQtYWdlbnQtaW5mbyJdfQ.Zm9yZ2Vk' \
     -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"request_deploy_approval","arguments":{"service":"checkout"}}}'
   ```
   kagent rejects it ("Invalid Agent identity credential"), and the call is refused. Asking
   `coder` to forge a token gets nowhere either: the model declines before the platform has to.

5. **The audit trail.** The log has one line per call: tool, agent, session, config revision,
   decision, approval id, including the forged attempt as `unverified`.

The same pattern carries to real tools: put an in-cluster GitHub MCP server behind agentgateway,
and "open a pull request" is the gated action.
