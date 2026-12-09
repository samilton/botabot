//! Linking a person's GitHub account to the lab's git-broker, so coding agents can use git and
//! open pull requests as that person without ever holding their credentials.
//!
//! Linking is GitHub's browser sign-in: Botabot opens GitHub's authorize page, GitHub sends the
//! browser back to the broker, and the broker redeems the code itself, so the GitHub token goes
//! from GitHub straight to the broker. Every call carries the
//! person's Entra sign-in, through the same gateway as kagent.

use anyhow::{Context, anyhow};
use serde_json::{Value, json};

use super::kagent::{agent, base_url, bearer, explain_status, with_auth};

#[derive(Clone, Debug)]
pub struct OrgLink {
    pub org: String,
    pub linked: bool,
    pub login: Option<String>,
}

/// An agent of yours tried to use GitHub in `org` before you'd linked it.
#[derive(Clone, Debug, PartialEq)]
pub struct Need {
    pub org: String,
    /// The kagent session (A2A context id) that tried.
    pub session: String,
    /// namespace/name
    pub agent: String,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub orgs: Vec<OrgLink>,
    pub needed: Vec<Need>,
}

#[derive(Clone, Debug)]
pub struct Started {
    pub link_id: String,
    /// GitHub's authorize page, to open in the browser.
    pub verification_uri: String,
    pub interval_secs: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Poll {
    Pending,
    Linked(String),
    Denied,
    Expired,
}

fn call(kagent_url: &str, method: &str, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
    let url = format!("{}/github/{path}", base_url(kagent_url));
    let token = bearer("")?.ok_or_else(|| anyhow!("sign in to Botabot first"))?;
    let resp = match method {
        "GET" => with_auth(agent().get(&url), Some(&token)).call(),
        _ => with_auth(agent().post(&url), Some(&token)).send_json(body.unwrap_or_else(|| json!({}))),
    }
    .with_context(|| format!("{method} {url}"))?;
    let status = resp.status();
    let text = resp.into_body().read_to_string().unwrap_or_default();
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !status.is_success() {
        if let Some(e) = value.get("error").and_then(Value::as_str) {
            return Err(anyhow!("{e}"));
        }
        if status.as_u16() == 404 {
            return Err(anyhow!("this kagent has no GitHub linking (git-broker isn't set up)"));
        }
        return Err(explain_status(status, &text));
    }
    Ok(value)
}

/// Which organizations can be linked, which are, and which your agents asked for.
pub fn status(kagent_url: &str) -> anyhow::Result<Status> {
    let v = call(kagent_url, "GET", "status", None)?;
    let s = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let needed = v
        .get("needed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|n| Need { org: s(n, "org"), session: s(n, "session"), agent: s(n, "agent") })
        .collect();
    let mut orgs: Vec<OrgLink> = v
        .get("orgs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|o| OrgLink {
            org: o.get("org").and_then(Value::as_str).unwrap_or_default().to_owned(),
            linked: o.get("linked").and_then(Value::as_bool).unwrap_or(false),
            login: o.get("login").and_then(Value::as_str).map(str::to_owned),
        })
        .filter(|o| !o.org.is_empty())
        .collect();
    orgs.sort_by(|a, b| a.org.to_lowercase().cmp(&b.org.to_lowercase()));
    Ok(Status { orgs, needed })
}

/// Starts GitHub's browser sign-in: open `verification_uri` (GitHub's authorize page). GitHub
/// sends the browser back to the broker, which redeems the code itself.
pub fn start_web(kagent_url: &str, org: &str) -> anyhow::Result<Started> {
    let v = call(kagent_url, "POST", &format!("link/{org}/web"), None)?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let started = Started {
        link_id: s("link_id"),
        verification_uri: s("authorize_url"),
        interval_secs: v.get("interval").and_then(Value::as_u64).unwrap_or(2).max(1),
    };
    if started.link_id.is_empty() || !started.verification_uri.starts_with("https://github.com/") {
        return Err(anyhow!("the broker didn't return a GitHub sign-in page"));
    }
    Ok(started)
}

pub fn poll(kagent_url: &str, org: &str, link_id: &str) -> anyhow::Result<Poll> {
    let v = call(kagent_url, "POST", &format!("link/{org}/poll"), Some(json!({"link_id": link_id})))?;
    Ok(match v.get("state").and_then(Value::as_str) {
        Some("linked") => Poll::Linked(v.get("login").and_then(Value::as_str).unwrap_or_default().to_owned()),
        Some("denied") => Poll::Denied,
        Some("pending") => Poll::Pending,
        Some("error") => {
            return Err(anyhow!("{}", v.get("error").and_then(Value::as_str).unwrap_or("linking failed")));
        }
        _ => Poll::Expired,
    })
}

pub fn unlink(kagent_url: &str, org: &str) -> anyhow::Result<()> {
    call(kagent_url, "POST", &format!("unlink/{org}"), None).map(|_| ())
}
