//! Linking a person's GitHub account to the lab's git-broker, so coding agents can use git and
//! open pull requests as that person without ever holding their credentials.
//!
//! The broker runs GitHub's device flow itself: Botabot only shows the code and opens GitHub,
//! and the GitHub token goes from GitHub straight to the broker. Every call carries the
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

#[derive(Clone, Debug)]
pub struct Started {
    pub link_id: String,
    pub user_code: String,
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

/// Which organizations can be linked, and which are.
pub fn status(kagent_url: &str) -> anyhow::Result<Vec<OrgLink>> {
    let v = call(kagent_url, "GET", "status", None)?;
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
    Ok(orgs)
}

pub fn start(kagent_url: &str, org: &str) -> anyhow::Result<Started> {
    let v = call(kagent_url, "POST", &format!("link/{org}"), None)?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    let started = Started {
        link_id: s("link_id"),
        user_code: s("user_code"),
        verification_uri: s("verification_uri"),
        interval_secs: v.get("interval").and_then(Value::as_u64).unwrap_or(5).max(1),
    };
    if started.link_id.is_empty() || started.user_code.is_empty() {
        return Err(anyhow!("the broker didn't return a code"));
    }
    Ok(started)
}

pub fn poll(kagent_url: &str, org: &str, link_id: &str) -> anyhow::Result<Poll> {
    let v = call(kagent_url, "POST", &format!("link/{org}/poll"), Some(json!({"link_id": link_id})))?;
    Ok(match v.get("state").and_then(Value::as_str) {
        Some("linked") => Poll::Linked(v.get("login").and_then(Value::as_str).unwrap_or_default().to_owned()),
        Some("denied") => Poll::Denied,
        Some("pending") => Poll::Pending,
        _ => Poll::Expired,
    })
}

pub fn unlink(kagent_url: &str, org: &str) -> anyhow::Result<()> {
    call(kagent_url, "POST", &format!("unlink/{org}"), None).map(|_| ())
}
