# Prompt flow

From pressing Enter in Botabot to the reply appearing. ✅ running in the lab.

```mermaid
sequenceDiagram
    autonumber
    participant U as Botabot
    participant GW as agentgateway (kagent)
    participant KC as kagent controller
    participant SB as Agent sandbox
    participant EG as Substrate egress gateway
    participant LLM as agentgateway (llm)
    participant A as Anthropic API
    participant T as MCP tool

    U->>GW: SendStreamingMessage<br/>/agents/{ns}/{name}, contextId
    GW->>KC: route /agents/*
    KC->>SB: wake the session's actor, deliver message
    SB->>EG: POST /v1/messages (placeholder key)
    EG->>LLM: granted origin only
    LLM->>A: real credential swapped in
    A-->>SB: streamed reply, maybe a tool request
    SB->>EG: MCP tools/call
    EG->>T: + session identity token
    T-->>SB: result
    SB-->>U: A2A events: status, tool calls, text chunks
```

| Step | What happens |
|---|---|
| 1 | Botabot sends an A2A 1.0 `SendStreamingMessage`. `contextId` = the kagent session, so follow-ups continue it. |
| 2–3 | The kagent controller finds the session's Substrate *actor* and wakes it in a gVisor sandbox (from a snapshot when idle). |
| 4–7 | The agent's runtime calls the model. See [Inference](Inference). |
| 8–10 | Tool calls leave through the same egress gateway, which attaches the session's identity. See [Agent identity](Agent-Identity). |
| 11 | The reply streams back as A2A events; Botabot renders text as it arrives and shows tool calls as cards. |

**Runtimes:** `claude-default` runs Claude Code in the sandbox; `kagent-default` runs kagent's Go
runtime. Both speak the same A2A to Botabot.

**Sessions:** one kagent session per Botabot session. The sandbox's `/data` survives between
turns and restarts.
