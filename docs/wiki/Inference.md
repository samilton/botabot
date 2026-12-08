# Inference

How an agent reaches the model without any API key existing. ✅ running in the lab.

```mermaid
flowchart LR
    subgraph sandbox [Agent sandbox]
      rt[Claude Code /<br/>kagent runtime]
    end
    rt -- "/v1/messages<br/>placeholder key" --> eg[Substrate<br/>egress gateway]
    eg -- "allowed origin only" --> llm[agentgateway llm]
    secret[(Secret:<br/>short-lived token)] --> llm
    llm -- "Authorization: Bearer" --> api[(Anthropic API)]

    subgraph refresher [Token refresher]
      sa[Kubernetes<br/>service-account token] --> ex[exchange]
    end
    ex -- "every ~10 min" --> secret
    ex <-- "WIF: JWT → token" --> api
```

## The credential exchange (Workload Identity Federation)

```mermaid
sequenceDiagram
    participant K as kubelet
    participant R as Refresher pod
    participant AN as Anthropic /v1/oauth/token
    participant S as Secret
    K->>R: projected SA token<br/>aud = https://api.anthropic.com, 10 min
    R->>AN: jwt-bearer grant + federation rule
    AN->>AN: check issuer keys, subject, audience
    AN-->>R: access token (~15 min)
    R->>S: store; renew at 2/3 of lifetime
```

## Who holds what

| Component | Holds | Can it leak a usable key? |
|---|---|---|
| Agent sandbox | placeholder string | No |
| agentgateway `llm` | current short-lived token (Secret) | Only for minutes |
| Refresher | Kubernetes token (aud: Anthropic) | Single-use, minutes |
| Anthropic Console | issuer's public keys + a rule | No secret stored |

## Setup, once per cluster

1. Console → Workload identity → **Issuer**: the cluster's service-account issuer, with its public keys inline.
2. **Service account** with access to the billing workspace.
3. **Rule**: subject `system:serviceaccount:<ns>:<refresher-sa>`, audience `https://api.anthropic.com`.

Failed exchanges show their reason under *Authentication events* in the Console.

## Notes

- agentgateway passes Anthropic's API through in its native format (`/v1/messages` → `Messages` route type).
- Runtimes that insist on a key get a placeholder Secret; agentgateway replaces the header.
- 🔜 Per-agent model identity: give the model config `actorJwt` and have agentgateway require it, so model use is attributed and limited per agent. See [Agent config](Agent-Config).
