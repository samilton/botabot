//! kagent backend: drive an agent hosted by kagent (https://kagent.dev) via A2A.
//!
//! kagent exposes every Agent resource at
//! `{controller}/api/a2a/{namespace}/{agent}/` (controller port 8083; use
//! `kubectl -n kagent port-forward svc/kagent-controller 8083` locally).
//! We speak A2A JSON-RPC: `message/stream` (SSE) for each prompt, keeping the
//! `contextId` so multi-turn conversations stay in one kagent session, and
//! `tasks/cancel` for interrupts.

use std::collections::HashSet;
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, anyhow};
use serde_json::{Value, json};

use super::{SessionCommand, SessionConfig, SessionEvent, SessionHandle};

#[derive(Default)]
struct Shared {
    context_id: Option<String>,
    task_id: Option<String>,
}

pub fn spawn(config: &SessionConfig) -> anyhow::Result<SessionHandle> {
    let endpoint = endpoint(config)?;
    let agent_ref = config.kagent_agent.trim().to_owned();
    let (cmd_tx, cmd_rx) = async_channel::unbounded::<SessionCommand>();
    let (ev_tx, ev_rx) = async_channel::unbounded::<SessionEvent>();
    let shared = Arc::new(Mutex::new(Shared {
        context_id: config.resume.clone().filter(|s| !s.is_empty()),
        task_id: None,
    }));

    // Fetch the agent card up front so a bad URL fails visibly and early.
    {
        let ev_tx = ev_tx.clone();
        let card_url = format!("{endpoint}.well-known/agent.json");
        let ctx = shared.lock().unwrap().context_id.clone();
        let agent_ref = agent_ref.clone();
        std::thread::spawn(move || match bearer(&agent_ref).and_then(|t| get_json(&card_url, t.as_deref())) {
            Ok(card) => {
                let name = card.get("name").and_then(Value::as_str).unwrap_or("agent");
                let _ = ev_tx.send_blocking(SessionEvent::Started {
                    session_id: ctx,
                    model: Some(format!("kagent:{name}")),
                });
                if let Some(acct) = crate::auth::account() {
                    let _ = ev_tx.send_blocking(SessionEvent::Notice(format!(
                        "Authenticated through the gateway as {} ({})",
                        acct.name, acct.username
                    )));
                }
                if let Some(desc) = card.get("description").and_then(Value::as_str) {
                    let _ = ev_tx.send_blocking(SessionEvent::Notice(desc.to_owned()));
                }
            }
            Err(e) => {
                let _ = ev_tx.send_blocking(SessionEvent::Stderr(format!(
                    "could not load agent card from {card_url}: {e:#}"
                )));
            }
        });
    }

    std::thread::spawn(move || {
        while let Ok(command) = cmd_rx.recv_blocking() {
            match command {
                SessionCommand::Prompt(text) => {
                    let endpoint = endpoint.clone();
                    let ev_tx = ev_tx.clone();
                    let shared = shared.clone();
                    let agent_ref = agent_ref.clone();
                    std::thread::spawn(move || {
                        let started = std::time::Instant::now();
                        let result = bearer(&agent_ref)
                            .and_then(|t| stream_message(&endpoint, &text, &shared, &ev_tx, t.as_deref()));
                        if let Err(e) = &result {
                            let _ = ev_tx.send_blocking(SessionEvent::Stderr(format!("{e:#}")));
                        }
                        shared.lock().unwrap().task_id = None;
                        let _ = ev_tx.send_blocking(SessionEvent::TurnFinished {
                            is_error: result.is_err(),
                            cost_usd: None,
                            duration_ms: Some(started.elapsed().as_millis() as u64),
                        });
                    });
                }
                SessionCommand::Interrupt => {
                    let task = shared.lock().unwrap().task_id.clone();
                    if let Some(task_id) = task {
                        let body = rpc("tasks/cancel", json!({"id": task_id}));
                        if let Err(e) = bearer(&agent_ref).and_then(|t| post(&endpoint, &body, false, t.as_deref())) {
                            let _ = ev_tx.send_blocking(SessionEvent::Stderr(format!("cancel failed: {e:#}")));
                        }
                    }
                }
                // kagent handles tool approval server-side; nothing to answer.
                SessionCommand::Permission { .. } => {}
                SessionCommand::Stop => {
                    let _ = ev_tx.send_blocking(SessionEvent::Exited(Some(0)));
                    break;
                }
            }
        }
    });

    Ok(SessionHandle {
        commands: cmd_tx,
        events: ev_rx,
    })
}

fn endpoint(config: &SessionConfig) -> anyhow::Result<String> {
    let base = config.kagent_url.trim().trim_end_matches('/');
    let base = if base.is_empty() { "http://127.0.0.1:8083" } else { base };
    let agent = config.kagent_agent.trim().trim_matches('/');
    let (ns, name) = match agent.split_once('/') {
        Some((ns, name)) => (ns, name),
        None if !agent.is_empty() => ("kagent", agent),
        None => return Err(anyhow!("set the kagent agent as namespace/name, e.g. kagent/k8s-agent")),
    };
    Ok(format!("{base}/api/a2a/{ns}/{name}/"))
}

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": uuid::Uuid::new_v4().to_string(), "method": method, "params": params})
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

/// Bearer token for this agent: an explicit env token, else Entra (if configured).
fn bearer(agent_ref: &str) -> anyhow::Result<Option<String>> {
    if let Ok(t) = std::env::var("BOTABOT_KAGENT_TOKEN")
        && !t.is_empty()
    {
        return Ok(Some(t));
    }
    let Some(cfg) = crate::auth::config() else { return Ok(None) };
    let Some(scope) = cfg.scope_for(agent_ref) else { return Ok(None) };
    crate::auth::access_token(&cfg, scope).map(Some)
}

fn with_auth<B>(req: ureq::RequestBuilder<B>, token: Option<&str>) -> ureq::RequestBuilder<B> {
    match token {
        Some(t) => req.header("Authorization", format!("Bearer {t}")),
        None => req,
    }
}

fn explain_status(status: ureq::http::StatusCode, body: &str) -> anyhow::Error {
    let body = body.trim();
    match status.as_u16() {
        401 => anyhow!("401 Unauthorized from the gateway: sign in with Entra (sidebar), or the token's issuer/audience doesn't match the gateway policy. {body}"),
        403 => anyhow!("403 Forbidden: agentgateway's authorization policy denied this identity (e.g. not in the operators group). {body}"),
        _ => anyhow!("HTTP {status}: {body}"),
    }
}

fn get_json(url: &str, token: Option<&str>) -> anyhow::Result<Value> {
    let mut resp = with_auth(agent().get(url), token).call()?;
    if !resp.status().is_success() {
        let status = resp.status();
        return Err(explain_status(status, &resp.into_body().read_to_string().unwrap_or_default()));
    }
    Ok(resp.body_mut().read_json()?)
}

fn post(url: &str, body: &Value, stream: bool, token: Option<&str>) -> anyhow::Result<ureq::http::Response<ureq::Body>> {
    let accept = if stream { "text/event-stream" } else { "application/json" };
    let resp = with_auth(agent().post(url), token)
        .header("Accept", accept)
        .send_json(body)
        .with_context(|| format!("POST {url}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.into_body().read_to_string().unwrap_or_default();
        return Err(explain_status(status, &text));
    }
    Ok(resp)
}

fn stream_message(
    endpoint: &str,
    text: &str,
    shared: &Arc<Mutex<Shared>>,
    ev_tx: &async_channel::Sender<SessionEvent>,
    token: Option<&str>,
) -> anyhow::Result<()> {
    let mut message = json!({
        "kind": "message",
        "role": "user",
        "messageId": uuid::Uuid::new_v4().to_string(),
        "parts": [{"kind": "text", "text": text}],
    });
    if let Some(ctx) = shared.lock().unwrap().context_id.clone() {
        message["contextId"] = json!(ctx);
    }
    let body = rpc("message/stream", json!({"message": message}));
    let resp = post(endpoint, &body, true, token)?;
    let is_sse = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/event-stream"));

    let mut seen = HashSet::new();
    let mut handle = |envelope: Value| -> anyhow::Result<()> {
        if let Some(err) = envelope.get("error") {
            return Err(anyhow!("A2A error: {err}"));
        }
        if let Some(result) = envelope.get("result") {
            for ev in translate(result, shared, &mut seen) {
                let _ = ev_tx.send_blocking(ev);
            }
        }
        Ok(())
    };

    let reader = BufReader::new(resp.into_body().into_reader());
    if is_sse {
        let mut data = String::new();
        for line in reader.lines() {
            let line = line?;
            if let Some(rest) = line.strip_prefix("data:") {
                data.push_str(rest.trim_start());
            } else if line.is_empty() && !data.is_empty() {
                handle(serde_json::from_str(&std::mem::take(&mut data))?)?;
            }
        }
        if !data.is_empty() {
            handle(serde_json::from_str(&data)?)?;
        }
    } else {
        handle(serde_json::from_reader(reader)?)?;
    }
    Ok(())
}

/// Translate one A2A result object (Task, Message, status or artifact update).
fn translate(result: &Value, shared: &Arc<Mutex<Shared>>, seen: &mut HashSet<String>) -> Vec<SessionEvent> {
    let mut out = Vec::new();
    if let Some(ctx) = result.get("contextId").and_then(Value::as_str) {
        let mut s = shared.lock().unwrap();
        if s.context_id.as_deref() != Some(ctx) {
            s.context_id = Some(ctx.to_owned());
            out.push(SessionEvent::SessionId(ctx.to_owned()));
        }
    }
    let kind = result.get("kind").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "task" => {
            if let Some(id) = result.get("id").and_then(Value::as_str) {
                shared.lock().unwrap().task_id = Some(id.to_owned());
            }
            push_status(result.get("status"), &mut out, seen);
            for artifact in result.get("artifacts").and_then(Value::as_array).into_iter().flatten() {
                push_parts(artifact.get("parts"), &mut out, seen);
            }
        }
        "status-update" => {
            if let Some(id) = result.get("taskId").and_then(Value::as_str) {
                shared.lock().unwrap().task_id = Some(id.to_owned());
            }
            push_status(result.get("status"), &mut out, seen);
        }
        "artifact-update" => push_parts(result.pointer("/artifact/parts"), &mut out, seen),
        "message" => {
            if result.get("role").and_then(Value::as_str) != Some("user") {
                push_parts(result.get("parts"), &mut out, seen);
            }
        }
        _ => {}
    }
    out
}

fn push_status(status: Option<&Value>, out: &mut Vec<SessionEvent>, seen: &mut HashSet<String>) {
    let Some(status) = status else { return };
    if let Some(msg) = status.get("message")
        && msg.get("role").and_then(Value::as_str) != Some("user")
    {
        push_parts(msg.get("parts"), out, seen);
    }
    match status.get("state").and_then(Value::as_str) {
        Some(s @ ("input-required" | "auth-required" | "failed" | "rejected" | "canceled")) => {
            out.push(SessionEvent::Notice(format!("task {s}")));
        }
        _ => {}
    }
}

fn push_parts(parts: Option<&Value>, out: &mut Vec<SessionEvent>, seen: &mut HashSet<String>) {
    for part in parts.and_then(Value::as_array).into_iter().flatten() {
        // Streams repeat content (status updates, then the final artifact); show it once.
        if !seen.insert(part.to_string()) {
            continue;
        }
        match part.get("kind").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = part.get("text").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                    if seen.insert(format!("text:{t}")) {
                        out.push(SessionEvent::AssistantText(t.to_owned()));
                    }
                }
            }
            Some("data") => {
                let data = part.get("data").cloned().unwrap_or(Value::Null);
                // kagent (ADK) encodes tool calls as data parts.
                if let Some(name) = data.get("name").and_then(Value::as_str) {
                    let id = data.get("id").and_then(Value::as_str).unwrap_or(name).to_owned();
                    if let Some(response) = data.get("response") {
                        let text = match response {
                            Value::String(s) => s.clone(),
                            // ADK wraps plain results as {"result": "..."}; MCP tools as {"content": [...]}.
                            other => match (other.get("result"), other.get("content")) {
                                (Some(Value::String(r)), _) => r.clone(),
                                (_, Some(content @ Value::Array(_))) => super::stream_json::content_text(content),
                                _ => serde_json::to_string_pretty(other).unwrap_or_default(),
                            },
                        };
                        let is_error = response.get("isError").and_then(Value::as_bool).unwrap_or(false);
                        out.push(SessionEvent::ToolResult { id, is_error, text });
                    } else {
                        out.push(SessionEvent::ToolUse {
                            id,
                            name: name.to_owned(),
                            input: data.get("args").cloned().unwrap_or(Value::Null),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_shapes() {
        let mut c = SessionConfig { kagent_agent: "kagent/k8s-agent".into(), ..Default::default() };
        assert_eq!(endpoint(&c).unwrap(), "http://127.0.0.1:8083/api/a2a/kagent/k8s-agent/");
        c.kagent_url = "https://kagent.example.com/".into();
        c.kagent_agent = "helm-agent".into();
        assert_eq!(endpoint(&c).unwrap(), "https://kagent.example.com/api/a2a/kagent/helm-agent/");
    }

    #[test]
    fn translates_stream_and_dedupes() {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let mut seen = HashSet::new();
        let status: Value = serde_json::from_str(r#"{"kind":"status-update","taskId":"t1","contextId":"c1","final":false,
            "status":{"state":"working","message":{"role":"agent","parts":[
              {"kind":"data","data":{"id":"f1","name":"k8s_get_resources","args":{"kind":"pod"}}},
              {"kind":"text","text":"Looking at pods"}]}}}"#).unwrap();
        let evs = translate(&status, &shared, &mut seen);
        assert!(matches!(evs[0], SessionEvent::SessionId(_)));
        assert!(matches!(evs[1], SessionEvent::ToolUse { .. }));
        assert!(matches!(evs[2], SessionEvent::AssistantText(_)));
        let artifact: Value = serde_json::from_str(r#"{"kind":"artifact-update","taskId":"t1","contextId":"c1",
            "artifact":{"parts":[{"kind":"text","text":"Looking at pods"}]}}"#).unwrap();
        assert!(translate(&artifact, &shared, &mut seen).is_empty());
        assert_eq!(shared.lock().unwrap().task_id.as_deref(), Some("t1"));
    }
}
