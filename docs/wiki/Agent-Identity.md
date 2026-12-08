# Agent identity

Three identities ride along with every prompt:

| Who | Identity | Proven by | Status |
|---|---|---|---|
| The person | Entra user + `Botabot.User` role | Entra sign-in (OIDC + PKCE) | ✅ server / 🔜 at the gateway |
| The agent session | Substrate actor JWT | Substrate's signer, checked by kagent | ✅ |
| The cluster | Kubernetes service account | Anthropic WIF | ✅ |
| The agent, in Entra | Entra **agent identity** | Entra Agent ID | 🔜 |

## In the cluster: actor identity ✅

```mermaid
sequenceDiagram
    participant SB as Agent sandbox
    participant EG as Substrate egress gateway
    participant T as MCP server
    participant KC as kagent AgentIdentityService
    SB->>EG: tools/call (no real credential)
    EG->>T: + Bearer actor JWT<br/>sub = actor/{ns}/session-…
    T->>KC: ResolveAgentIdentity(token)
    KC-->>T: agent ns/name, labels (live),<br/>session, config revision
    T-->>SB: answer decided by identity
```

- Turned on per tool server or model: `actorJwt: {audiences: [...]}`.
- The agent never sees the token, so it can't copy or forge it.
- The token names the **session**; kagent maps it to the **agent**, checking signature, session binding and that the agent still exists.
- Labels are read live: relabelling an agent changes what tools allow on the next call.

## In Entra: Agent ID 🔜

Each kagent agent gets an Entra **agent identity**, created from one **agent identity blueprint**
for Botabot. Microsoft services (Graph, WorkIQ) then see *which agent*, and optionally *for whom*.

```mermaid
flowchart TB
    bp[Agent identity blueprint<br/>holds the only credential] --> ai1[Agent identity<br/>kagent/coder]
    bp --> ai2[Agent identity<br/>kagent/k8s-helper]
    fic[Federated credential:<br/>cluster's OIDC issuer] --> bp
```

### Getting a token for an agent (no secret)

```mermaid
sequenceDiagram
    participant SB as Agent sandbox
    participant EG as Egress gateway / broker
    participant KC as kagent
    participant E as Entra token endpoint
    participant G as Microsoft API
    SB->>EG: call Graph (placeholder)
    EG->>KC: actor JWT → which agent?
    KC-->>EG: kagent/coder → agent identity client id
    EG->>E: 1. blueprint: client_credentials<br/>assertion = cluster token<br/>scope = api://AzureADTokenExchange/.default<br/>fmi_path = agent identity
    E-->>EG: T1
    EG->>E: 2. agent identity: client_assertion = T1<br/>scope = Graph
    E-->>EG: agent's token
    EG->>G: call as kagent/coder
```

### Acting for a user (WorkIQ, mail, files)

Same two steps; step 2 also carries the user's token and `requested_token_use=on_behalf_of`.

```mermaid
flowchart LR
    u[User signs in<br/>to Botabot] --> tc[User token<br/>aud = blueprint]
    tc --> obo[Step 2 + user token<br/>on_behalf_of]
    t1[T1 from blueprint] --> obo
    obo --> tok[Token: agent kagent/coder<br/>acting for user]
```

### What it takes

| Need | How |
|---|---|
| Agent ID in the tenant | Blueprint + one agent identity per kagent agent (admin roles; currently preview) |
| Mapping | kagent agent → agent identity client id (e.g. an annotation on the Agent) |
| Credential with no secret | Blueprint federated credential trusting the cluster's OIDC issuer; Entra must reach the issuer's public keys (EKS: public already; lab: publish them) |
| Exchange outside the sandbox | A broker at the gateway does both token steps; the agent sees only a placeholder |
| User delegation | Botabot requests a user token for the blueprint and hands it to the broker for the session |
| Consent | Delegated permissions pre-authorized on the blueprint (agent identities can't run interactive consent) |

**Open questions:** how the user's token reaches the broker per session; which Microsoft APIs
(WorkIQ, Graph) and permissions to start with.

References: Microsoft Learn: [Agent identities](https://learn.microsoft.com/en-us/entra/agent-id/agent-identities),
[On-behalf-of flow](https://learn.microsoft.com/en-us/entra/agent-id/agent-on-behalf-of-oauth-flow),
[Blueprint credentials](https://learn.microsoft.com/en-us/entra/agent-id/manage-agent-blueprint).
