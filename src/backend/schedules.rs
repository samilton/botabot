//! kagent's scheduled runs: a prompt sent to an agent on a cron schedule, each firing in a new
//! session owned by whoever created the schedule.
//!
//! kagent serves `ScheduledRunService` over gRPC, and over gRPC-Web (HTTP/1.1) on the same port
//! under `/api`. We speak gRPC-Web: protobuf messages in length-prefixed frames, with the status
//! in a trailer frame. The messages below mirror `proto/kagent/api/v1/scheduled_runs.proto`
//! (only the fields we use; protobuf skips the rest).

use std::io::Read;
use std::time::{Duration, SystemTime};

use anyhow::{Context, anyhow, bail};
use prost::Message;

use super::kagent::{agent, base_url, bearer, explain_status, with_auth};

#[derive(Clone, PartialEq, Message)]
struct ResourceReference {
    #[prost(string, tag = "1")]
    namespace: String,
    #[prost(string, tag = "2")]
    name: String,
}

#[derive(Clone, PartialEq, Message)]
struct Timestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

#[derive(Clone, PartialEq, Message)]
struct ProtoDuration {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

#[derive(Clone, PartialEq, Message)]
struct Config {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, tag = "2")]
    schedule: String,
    #[prost(string, tag = "3")]
    time_zone: String,
    #[prost(string, tag = "4")]
    prompt: String,
    #[prost(bool, tag = "5")]
    paused: bool,
    #[prost(message, optional, tag = "6")]
    execution_timeout: Option<ProtoDuration>,
}

#[derive(Clone, PartialEq, Message)]
struct ScheduledRunPb {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    creator: String,
    #[prost(message, optional, tag = "11")]
    agent: Option<ResourceReference>,
    #[prost(message, optional, tag = "5")]
    config: Option<Config>,
    #[prost(string, tag = "6")]
    etag: String,
    #[prost(message, optional, tag = "7")]
    next_execution_time: Option<Timestamp>,
}

#[derive(Clone, PartialEq, Message)]
struct PageRequest {
    #[prost(int32, tag = "1")]
    limit: i32,
    #[prost(string, tag = "2")]
    page_token: String,
}

#[derive(Clone, PartialEq, Message)]
struct PageResponse {
    #[prost(string, tag = "1")]
    next_page_token: String,
}

#[derive(Clone, PartialEq, Message)]
struct ListRequest {
    #[prost(message, optional, tag = "1")]
    page: Option<PageRequest>,
}

#[derive(Clone, PartialEq, Message)]
struct ListResponse {
    #[prost(message, repeated, tag = "1")]
    scheduled_runs: Vec<ScheduledRunPb>,
    #[prost(message, optional, tag = "2")]
    page: Option<PageResponse>,
}

#[derive(Clone, PartialEq, Message)]
struct CreateRequest {
    #[prost(string, tag = "3")]
    request_id: String,
    #[prost(message, optional, tag = "4")]
    config: Option<Config>,
    #[prost(message, optional, tag = "5")]
    agent: Option<ResourceReference>,
}

#[derive(Clone, PartialEq, Message)]
struct OneRun {
    #[prost(message, optional, tag = "1")]
    scheduled_run: Option<ScheduledRunPb>,
}

#[derive(Clone, PartialEq, Message)]
struct UpdateRequest {
    #[prost(string, tag = "1")]
    scheduled_run_id: String,
    #[prost(string, tag = "2")]
    etag: String,
    #[prost(message, optional, tag = "3")]
    config: Option<Config>,
}

#[derive(Clone, PartialEq, Message)]
struct ByIdRequest {
    #[prost(string, tag = "1")]
    scheduled_run_id: String,
}

#[derive(Clone, PartialEq, Message)]
struct TriggerRequest {
    #[prost(string, tag = "1")]
    scheduled_run_id: String,
    #[prost(string, tag = "2")]
    request_id: String,
}

#[derive(Clone, PartialEq, Message)]
struct Execution {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "3")]
    scheduled_run_id: String,
    #[prost(message, optional, tag = "7")]
    created_at: Option<Timestamp>,
    #[prost(string, tag = "9")]
    session_id: String,
    #[prost(int32, tag = "10")]
    state: i32,
    #[prost(string, tag = "13")]
    failure_reason: String,
}

#[derive(Clone, PartialEq, Message)]
struct TriggerResponse {
    #[prost(message, optional, tag = "1")]
    execution: Option<Execution>,
}

#[derive(Clone, PartialEq, Message)]
struct ListExecutionsRequest {
    #[prost(string, tag = "1")]
    scheduled_run_id: String,
    #[prost(message, optional, tag = "2")]
    page: Option<PageRequest>,
}

#[derive(Clone, PartialEq, Message)]
struct ListExecutionsResponse {
    #[prost(message, repeated, tag = "1")]
    executions: Vec<Execution>,
}

/// A schedule, as the UI shows it.
#[derive(Clone, Debug)]
pub struct Schedule {
    pub id: String,
    /// namespace/name
    pub agent: String,
    pub name: String,
    /// Five-field cron, e.g. `0 9 * * 1-5`.
    pub cron: String,
    pub time_zone: String,
    pub prompt: String,
    pub paused: bool,
    pub next: Option<SystemTime>,
    etag: String,
}

/// One firing of a schedule: its session is a normal kagent session (open it to read the run).
#[derive(Clone, Debug)]
pub struct Run {
    pub session_id: String,
    pub state: &'static str,
    pub started: Option<SystemTime>,
    pub failure: String,
}

/// What a new schedule asks for.
#[derive(Clone, Debug, Default)]
pub struct NewSchedule {
    pub agent: String,
    pub name: String,
    pub cron: String,
    pub time_zone: String,
    pub prompt: String,
}

fn time(t: Option<Timestamp>) -> Option<SystemTime> {
    t.filter(|t| t.seconds > 0).map(|t| SystemTime::UNIX_EPOCH + Duration::new(t.seconds as u64, t.nanos.max(0) as u32))
}

fn reference(agent_ref: &str) -> anyhow::Result<ResourceReference> {
    let (namespace, name) = agent_ref.split_once('/').ok_or_else(|| anyhow!("agent must be namespace/name"))?;
    Ok(ResourceReference { namespace: namespace.into(), name: name.into() })
}

impl From<ScheduledRunPb> for Schedule {
    fn from(r: ScheduledRunPb) -> Self {
        let c = r.config.unwrap_or_default();
        Schedule {
            agent: r.agent.map(|a| format!("{}/{}", a.namespace, a.name)).unwrap_or_default(),
            name: c.name,
            cron: c.schedule,
            time_zone: c.time_zone,
            prompt: c.prompt,
            paused: c.paused,
            next: time(r.next_execution_time),
            etag: r.etag,
            id: r.id,
        }
    }
}

fn state_label(state: i32) -> &'static str {
    match state {
        1 => "pending",
        2 => "running",
        3 => "succeeded",
        4 => "failed",
        5 => "timed out",
        _ => "unknown",
    }
}

/// Frames one message the gRPC-Web way: a zero flag byte, a big-endian length, the bytes.
fn frame(message: &impl Message) -> Vec<u8> {
    let body = message.encode_to_vec();
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(0);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Splits a gRPC-Web reply into its message and its status (from trailers or headers).
fn unframe(bytes: &[u8], header_status: Option<(String, String)>) -> anyhow::Result<Vec<u8>> {
    let (mut message, mut status) = (None, header_status);
    let mut rest = bytes;
    while rest.len() >= 5 {
        let flag = rest[0];
        let len = u32::from_be_bytes([rest[1], rest[2], rest[3], rest[4]]) as usize;
        let data = rest.get(5..5 + len).ok_or_else(|| anyhow!("truncated gRPC-Web frame"))?;
        if flag & 0x80 != 0 {
            let text = String::from_utf8_lossy(data);
            let field = |k: &str| {
                text.lines()
                    .find_map(|l| l.split_once(':').filter(|(n, _)| n.trim().eq_ignore_ascii_case(k)).map(|(_, v)| v.trim().to_owned()))
            };
            if let Some(code) = field("grpc-status") {
                status = Some((code, field("grpc-message").unwrap_or_default()));
            }
        } else {
            message = Some(data.to_vec());
        }
        rest = &rest[5 + len..];
    }
    match status {
        Some((code, _)) if code == "0" => Ok(message.unwrap_or_default()),
        Some((code, msg)) => Err(grpc_error(&code, &percent_decode(&msg))),
        None => bail!("kagent's reply has no gRPC status"),
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn grpc_error(code: &str, message: &str) -> anyhow::Error {
    let what = match code {
        "3" => "invalid",
        "5" => "not found",
        "6" => "already exists",
        "7" => "not allowed",
        "9" | "10" => "changed elsewhere; reload and try again",
        "12" => "this kagent doesn't support scheduled runs",
        "16" => "not signed in",
        _ => "failed",
    };
    anyhow!("{what}: {message} (gRPC {code})")
}

fn call<Req: Message, Resp: Message + Default>(kagent_url: &str, method: &str, request: &Req) -> anyhow::Result<Resp> {
    let url = format!("{}/api/kagent.api.v1.ScheduledRunService/{method}", base_url(kagent_url));
    let token = bearer("")?;
    let mut resp = with_auth(agent().post(&url), token.as_deref())
        .header("Content-Type", "application/grpc-web+proto")
        .header("Accept", "application/grpc-web+proto")
        .header("X-Grpc-Web", "1")
        .send(&frame(request)[..])
        .with_context(|| format!("POST {url}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(explain_status(status, &resp.into_body().read_to_string().unwrap_or_default()));
    }
    let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let header_status = header("grpc-status").map(|c| (c, header("grpc-message").unwrap_or_default()));
    let mut bytes = Vec::new();
    resp.body_mut().as_reader().read_to_end(&mut bytes)?;
    let message = unframe(&bytes, header_status).with_context(|| format!("{method}"))?;
    Resp::decode(&message[..]).with_context(|| format!("{method} reply"))
}

/// The person's schedules (kagent shows each person the ones they may read).
pub fn list(kagent_url: &str) -> anyhow::Result<Vec<Schedule>> {
    let (mut out, mut token) = (Vec::new(), String::new());
    loop {
        let reply: ListResponse =
            call(kagent_url, "ListScheduledRuns", &ListRequest { page: Some(PageRequest { limit: 100, page_token: token }) })?;
        out.extend(reply.scheduled_runs.into_iter().map(Schedule::from));
        token = reply.page.map(|p| p.next_page_token).unwrap_or_default();
        if token.is_empty() {
            return Ok(out);
        }
    }
}

fn config(s: &NewSchedule, paused: bool) -> Config {
    Config {
        name: s.name.trim().into(),
        schedule: s.cron.trim().into(),
        time_zone: s.time_zone.trim().into(),
        prompt: s.prompt.trim().into(),
        paused,
        execution_timeout: None,
    }
}

pub fn create(kagent_url: &str, s: &NewSchedule) -> anyhow::Result<Schedule> {
    let reply: OneRun = call(
        kagent_url,
        "CreateScheduledRun",
        &CreateRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            config: Some(config(s, false)),
            agent: Some(reference(&s.agent)?),
        },
    )?;
    reply.scheduled_run.map(Schedule::from).ok_or_else(|| anyhow!("kagent returned no schedule"))
}

/// Pauses or resumes a schedule, keeping the rest of it.
pub fn set_paused(kagent_url: &str, s: &Schedule, paused: bool) -> anyhow::Result<Schedule> {
    let wanted = NewSchedule {
        agent: s.agent.clone(),
        name: s.name.clone(),
        cron: s.cron.clone(),
        time_zone: s.time_zone.clone(),
        prompt: s.prompt.clone(),
    };
    let reply: OneRun = call(
        kagent_url,
        "UpdateScheduledRun",
        &UpdateRequest { scheduled_run_id: s.id.clone(), etag: s.etag.clone(), config: Some(config(&wanted, paused)) },
    )?;
    reply.scheduled_run.map(Schedule::from).ok_or_else(|| anyhow!("kagent returned no schedule"))
}

pub fn delete(kagent_url: &str, id: &str) -> anyhow::Result<()> {
    let _: OneRun = call(kagent_url, "DeleteScheduledRun", &ByIdRequest { scheduled_run_id: id.into() })?;
    Ok(())
}

/// Runs a schedule now; the run's session id comes back once kagent has made it.
pub fn run_now(kagent_url: &str, id: &str) -> anyhow::Result<Run> {
    let reply: TriggerResponse = call(
        kagent_url,
        "TriggerScheduledRun",
        &TriggerRequest { scheduled_run_id: id.into(), request_id: uuid::Uuid::new_v4().to_string() },
    )?;
    reply.execution.map(Run::from).ok_or_else(|| anyhow!("kagent returned no run"))
}

/// A schedule's recent runs, newest first.
pub fn runs(kagent_url: &str, id: &str) -> anyhow::Result<Vec<Run>> {
    let reply: ListExecutionsResponse = call(
        kagent_url,
        "ListScheduledRunExecutions",
        &ListExecutionsRequest { scheduled_run_id: id.into(), page: Some(PageRequest { limit: 20, page_token: String::new() }) },
    )?;
    let mut runs: Vec<Run> = reply.executions.into_iter().map(Run::from).collect();
    runs.sort_by(|a, b| b.started.cmp(&a.started));
    Ok(runs)
}

impl From<Execution> for Run {
    fn from(e: Execution) -> Self {
        Run { session_id: e.session_id, state: state_label(e.state), started: time(e.created_at), failure: e.failure_reason }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_with_trailers() {
        let msg = ListRequest { page: Some(PageRequest { limit: 5, page_token: String::new() }) };
        let mut reply = frame(&msg);
        let trailer = b"grpc-status: 0\r\ngrpc-message: \r\n";
        reply.push(0x80);
        reply.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
        reply.extend_from_slice(trailer);
        let body = unframe(&reply, None).unwrap();
        assert_eq!(ListRequest::decode(&body[..]).unwrap(), msg);

        let mut bad = Vec::new();
        let trailer = b"grpc-status: 7\r\ngrpc-message: not%20yours\r\n";
        bad.push(0x80);
        bad.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
        bad.extend_from_slice(trailer);
        let err = unframe(&bad, None).unwrap_err().to_string();
        assert!(err.contains("not allowed: not yours"), "{err}");
        // Trailers-only replies carry the status in the headers.
        assert!(unframe(&[], Some(("16".into(), "no token".into()))).is_err());
    }

    /// `BOTABOT_LIVE_KAGENT=http://host:8083 BOTABOT_LIVE_AGENT=ns/name cargo test -- --ignored live_schedules`
    #[test]
    #[ignore]
    fn live_schedules() {
        let url = std::env::var("BOTABOT_LIVE_KAGENT").expect("set BOTABOT_LIVE_KAGENT");
        let agent = std::env::var("BOTABOT_LIVE_AGENT").expect("set BOTABOT_LIVE_AGENT");
        let before = list(&url).unwrap();
        println!("LIST {} schedules", before.len());
        let made = create(
            &url,
            &NewSchedule {
                agent,
                name: "botabot live test".into(),
                cron: "0 3 1 1 *".into(),
                time_zone: "UTC".into(),
                prompt: "Reply with just the word scheduled.".into(),
            },
        )
        .unwrap();
        println!("CREATED {} next {:?}", made.id, made.next);
        let paused = set_paused(&url, &made, true).unwrap();
        assert!(paused.paused);
        let run = run_now(&url, &made.id).unwrap();
        println!("RAN session {:?} state {}", run.session_id, run.state);
        println!("RUNS {:?}", runs(&url, &made.id).unwrap().iter().map(|r| r.state).collect::<Vec<_>>());
        delete(&url, &made.id).unwrap();
        assert!(!list(&url).unwrap().iter().any(|s| s.id == made.id));
        println!("DELETED");
    }
}
