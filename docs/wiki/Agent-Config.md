# Agent config

One coding agent, wired for model access, tools, identity and egress. Fields are kagent 1.0
(`api.kagent.dev/v1alpha3`) and agentgateway (`agentgateway.dev/v1alpha1`).
✅ = running in the lab · 🔜 = planned.

```mermaid
flowchart LR
    agent[Agent coder] --> tpl[AgentTemplate coder]
    agent --> h[Harness claude-default]
    agent --> ep[EgressPolicy github-push]
    tpl --> mc[ModelConfig claude-coder]
    tpl --> mcp1[RemoteMCPServer whoami]
    tpl --> mcp2[RemoteMCPServer github]
    tpl --> sk[Skills from git]
```

## Model: through agentgateway

```yaml
apiVersion: api.kagent.dev/v1alpha3
kind: ModelConfig
metadata:
  name: claude-coder
  namespace: kagent
spec:
  provider: Anthropic
  model: claude-sonnet-5-5
  anthropic:
    baseUrl: http://llm.agentgateway-system.svc.cluster.local:8080   # ✅ never Anthropic directly
  # ✅ today: a placeholder the gateway replaces
  apiKeySecret: agentgateway-placeholder
  apiKeySecretKey: ANTHROPIC_API_KEY
  # 🔜 instead: the session's own identity, so the gateway knows which agent is calling
  # actorJwt:
  #   audiences: [llm-gateway]
  #   expirationSeconds: 900
```

🔜 The gateway then insists on that identity:

```yaml
apiVersion: agentgateway.dev/v1alpha1
kind: AgentgatewayPolicy
metadata:
  name: llm-agents-only
  namespace: agentgateway-system
spec:
  targetRefs:
    - {group: gateway.networking.k8s.io, kind: HTTPRoute, name: anthropic}
  traffic:
    jwtAuthentication:
      mode: Strict
      providers:
        - issuer: https://idp.ate-system.svc          # Substrate's actor issuer
          audiences: [llm-gateway]
          jwks:
            remote:
              url: https://idp.ate-system.svc/openid/v1/jwks
```

## Tools: allow-listed, identity attached

```yaml
apiVersion: api.kagent.dev/v1alpha3
kind: RemoteMCPServer
metadata:
  name: github                                           # 🔜 in-cluster GitHub MCP server
  namespace: kagent
spec:
  description: GitHub, behind agentgateway
  protocol: STREAMABLE_HTTP
  url: http://mcp.agentgateway-system.svc.cluster.local:8080/github/mcp
  actorJwt:                                              # each call carries the session identity
    audiences: [github-mcp, kagent-agent-info]
    expirationSeconds: 900
```

## The template: behaviour, tools, skills

```yaml
apiVersion: api.kagent.dev/v1alpha3
kind: AgentTemplate
metadata:
  name: coder
  namespace: kagent
spec:
  description: Writes, runs and fixes code in its own sandboxed workspace.
  modelConfig:
    name: claude-coder
  systemPrompt: |
    You are a careful software engineer. Work in /data/workspace; run what you change.
  tools:
    - mcp:                                               # ✅ identity demo
        server: {kind: RemoteMCPServer, name: whoami}
    - mcp:                                               # 🔜
        server: {kind: RemoteMCPServer, name: github}
        tools:                                           # allow-list: nothing else is exposed
          - get_file_contents
          - search_code
          - list_pull_requests
          - create_pull_request
        requireApproval: true                            # a person approves each call
  skills:                                                # 🔜 team conventions as Agent Skills
    - name: our-pr-style
      source:
        git:
          url: https://github.com/<org>/agent-skills
          commit: <sha>                                  # pinned
        path: skills/pr-style
```

## The agent: who it is, where it runs, what it may reach

```yaml
apiVersion: api.kagent.dev/v1alpha3
kind: Agent
metadata:
  name: coder
  namespace: kagent
  labels:
    botabot.dev/kind: coding                             # ✅ tools decide by this, live
  annotations:
    botabot.dev/entra-agent-id: <agent identity client id>   # 🔜 Entra Agent ID mapping
spec:
  template:
    ref: {name: coder}
  harnessRef:
    name: claude-default                                 # ✅ Claude Code in gVisor
  egressPolicyRefs:
    - name: github-push                                  # 🔜
---
# 🔜 git push without the agent ever holding the token: the egress gateway adds it.
apiVersion: api.kagent.dev/v1alpha3
kind: EgressPolicy
metadata:
  name: github-push
  namespace: kagent
spec:
  destinations:
    - origin: https://github.com
      authentication:
        header: Authorization
        prefix: "Basic "
        secretKeyRef: {name: github-app-token, key: basic}
```

## What each piece controls

| Concern | Where |
|---|---|
| Which model, via which gateway | `ModelConfig` |
| Which tools, which of their functions, approvals | `AgentTemplate.tools` |
| Who the agent is to tools | `actorJwt` on `RemoteMCPServer` / `ModelConfig` + `Agent` labels |
| What the sandbox can reach, with what credential | `EgressPolicy` (+ the harness's grants) |
| Runtime and isolation | `Harness` (`claude-default`, gVisor) |
