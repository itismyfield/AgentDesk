use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

pub use crate::services::agent_protocol::choice::{
    CHOICE_REQUESTS, ChoiceRequest, only_permission, permission_expired, permission_open,
    permission_stopped,
};
use crate::services::agent_protocol::choice::{
    Pending, expire_pending, permission_call, stop_pending,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{HookEventKind, relay_receipts as receipt};
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, context_path, decode_binding_header,
};

#[derive(Clone, Debug, Serialize)]
pub struct HookEvent {
    pub provider: String,
    pub session_id: String,
    pub kind: HookEventKind,
    pub received_at: DateTime<Utc>,
    pub payload: Value,
    #[serde(skip)]
    pub fanout: Option<HookFanout>,
    #[serde(skip)]
    pub original_context: Option<BindingContext>,
}

#[derive(Clone, Debug)]
pub struct HookFanout {
    pub origin_session_id: String,
    pub primary_discarded: bool,
}

#[cfg(any(test, feature = "test-support"))]
impl Default for HookEvent {
    fn default() -> Self {
        Self {
            provider: String::new(),
            session_id: String::new(),
            kind: HookEventKind::Unknown(String::new()),
            received_at: Utc::now(),
            payload: Value::Null,
            fanout: None,
            original_context: None,
        }
    }
}

pub(super) fn original_context(headers: &axum::http::HeaderMap) -> Option<BindingContext> {
    let envelope = decode_binding_header(headers.get(BINDING_HEADER)?.to_str().ok()?).ok()?;
    match envelope.context {
        CapturedContext::Captured(context) => Some(*context),
        CapturedContext::Absent(_) => None,
    }
}

const KEPT_CALLS: usize = 64;

static SEQ: AtomicU64 = AtomicU64::new(1);
static EXECUTIONS: LazyLock<Mutex<HashMap<String, Execution>>> = LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Tool {
    agent: Option<String>,
    agent_type: String,
    input: u64,
    detail: ChoiceRequest,
}

impl Tool {
    fn same(&self, other: &Self) -> bool {
        self.agent == other.agent && self.input == other.input && self.detail == other.detail
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct KeptChoice(Value, String, Tool);

#[derive(Default)]
struct Execution {
    prompt: Value,
    calls: Vec<(String, Tool)>,
    asked: Vec<(u64, Option<String>, Tool)>,
    answers: Vec<(u64, String, Option<String>, Value)>,
    overflow: HashSet<Option<String>>,
}

impl Execution {
    fn retire(&mut self, agent: Option<&str>) -> bool {
        self.calls.retain(|(_, t)| t.agent.as_deref() != agent);
        self.asked.retain(|(_, _, t)| t.agent.as_deref() != agent);
        self.answers
            .retain(|(_, _, owner, _)| owner.as_deref() != agent);
        self.overflow.remove(&agent.map(str::to_owned));
        let empty = self.calls.is_empty() && self.asked.is_empty() && self.answers.is_empty();
        empty && self.overflow.is_empty()
    }
}

fn executions() -> std::sync::MutexGuard<'static, HashMap<String, Execution>> {
    EXECUTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

fn keep<T>(items: &mut Vec<T>, item: T) -> Option<T> {
    let lost = (items.len() == KEPT_CALLS).then(|| items.remove(0));
    items.push(item);
    lost
}

pub fn note_choice_hook(nonce: &str, kind: &HookEventKind, payload: &Value, at: DateTime<Utc>) {
    use std::hash::BuildHasher;
    static INPUTS: LazyLock<std::hash::RandomState> = LazyLock::new(std::hash::RandomState::new);
    let agent = payload["agent_id"].as_str();
    if !payload["agent_id"].is_null() && agent.is_none_or(str::is_empty) {
        return;
    }
    let root = agent.is_none();
    let mut executions = executions();
    if (matches!(kind, HookEventKind::Stop | HookEventKind::StopFailure) && root)
        || (*kind == HookEventKind::SubagentStop && !root)
    {
        stop_pending(nonce, at, Some(&payload["agent_id"]));
        if executions.get_mut(nonce).is_some_and(|e| e.retire(agent)) {
            executions.remove(nonce);
        }
        return;
    }
    if *kind == HookEventKind::PermissionDenied {
        drop(executions);
        expire_pending(nonce, payload, at);
        return;
    }
    let Some(name) = payload["tool_name"].as_str() else {
        return;
    };
    let input = &payload["tool_input"];
    let tool = || {
        if name != "AskUserQuestion" {
            return None;
        }
        Some(Tool {
            detail: ChoiceRequest::single(input, "label")?,
            input: INPUTS.hash_one((name, input)),
            agent: agent.map(str::to_owned),
            agent_type: payload["agent_type"].as_str().unwrap_or("").into(),
        })
    };
    let execution = executions.entry(nonce.to_owned()).or_default();
    if root
        && matches!(
            kind,
            HookEventKind::PreToolUse | HookEventKind::PermissionRequest
        )
        && payload["prompt_id"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && execution.prompt != payload["prompt_id"]
    {
        execution.retire(None);
        execution.prompt = payload["prompt_id"].clone();
    }
    let id = payload["tool_use_id"].as_str().filter(|id| !id.is_empty());
    match (kind, id) {
        (HookEventKind::PreToolUse, Some(id)) => {
            let Some(tool) = tool() else { return };
            execution
                .calls
                .retain(|(known, call)| known != id || call.agent.as_deref() != agent);
            let lost = keep(&mut execution.calls, (id.to_owned(), tool));
            execution.overflow.extend(lost.map(|(_, t)| t.agent));
        }
        (HookEventKind::PermissionRequest, _) => {
            let Some(tool) = tool() else { return };
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let lost = keep(&mut execution.asked, (seq, id.map(str::to_owned), tool));
            execution.overflow.extend(lost.map(|(_, _, t)| t.agent));
        }
        (HookEventKind::PostToolUse | HookEventKind::PostToolUseFailure, Some(id)) => {
            let same =
                |(known, call): &(String, Tool)| known == id && call.agent.as_deref() == agent;
            let Some(at) = execution.calls.iter().position(same) else {
                return;
            };
            let (id, call) = execution.calls.remove(at);
            let unique = !execution.calls.iter().any(|(_, other)| call.same(other));
            let matches_call = |(_, expected, asked): &(u64, Option<String>, Tool)| {
                asked.same(&call) && expected.as_ref().map_or(unique, |known| known == &id)
            };
            let mut matched = execution.asked.iter().filter(|t| matches_call(t));
            let seq = matched.next().map(|t| t.0);
            let seq = seq.filter(|_| matched.next().is_none());
            execution.asked.retain(|t| !matches_call(t));
            let answer = match &call.detail {
                ChoiceRequest::Question { title, .. } if name == "AskUserQuestion" => {
                    payload["tool_response"]["answers"][title].clone()
                }
                _ => return,
            };
            if let Some(seq) = seq {
                let _ = keep(&mut execution.answers, (seq, id, call.agent, answer));
            }
        }
        _ => return,
    }
    drop(executions);
    CHOICE_REQUESTS.send_modify(|_| {});
}

pub fn choice_request(
    nonce: &str,
    shown: impl Fn(&ChoiceRequest) -> bool,
) -> Option<(u64, String, ChoiceRequest, Option<String>)> {
    let executions = executions();
    let Execution { asked, calls, .. } = executions.get(nonce).filter(|e| e.overflow.is_empty())?;
    let mut requests = asked.iter().filter(|(_, _, t)| shown(&t.detail));
    let mut matching = calls.iter().filter(|(_, t)| shown(&t.detail));
    let (seq, expected, asked) = requests.next()?;
    let (id, call) = matching.next()?;
    let name = if asked.agent_type.is_empty() {
        &call.agent_type
    } else {
        &asked.agent_type
    };
    let agent = asked.agent.as_ref().map(|_| name.clone());
    (asked.same(call)
        && expected.as_ref().is_none_or(|expected| expected == id)
        && requests.next().is_none()
        && matching.next().is_none()
        && calls.iter().filter(|(known, _)| known == id).count() == 1)
        .then(|| (*seq, id.clone(), asked.detail.clone(), agent))
}

pub fn keep_choice_request(nonce: &str, id: &str) -> Option<KeptChoice> {
    let executions = executions();
    let Execution { prompt, calls, .. } = executions.get(nonce)?;
    let (_, tool) = calls.iter().find(|(known, _)| known == id)?;
    Some(KeptChoice(prompt.clone(), id.to_owned(), tool.clone()))
}

pub fn restore_choice_request(nonce: &str, KeptChoice(prompt, id, tool): KeptChoice) {
    let mut executions = executions();
    let execution = executions.entry(nonce.to_owned()).or_default();
    if execution.prompt.is_null() {
        execution.prompt = prompt;
    }
    if matches!(tool.detail, ChoiceRequest::Question { .. })
        && execution.calls.len() < KEPT_CALLS
        && execution.asked.len() < KEPT_CALLS
        && !execution.calls.iter().any(|(known, _)| *known == id)
    {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        execution.asked.push((seq, Some(id.clone()), tool.clone()));
        execution.calls.push((id, tool));
    }
}

pub fn choice_answer(nonce: &str, seq: u64, id: &str) -> Option<Value> {
    executions()
        .get(nonce)?
        .answers
        .iter()
        .find_map(|(known, call, _, answer)| (*known == seq && call == id).then(|| answer.clone()))
}

pub fn settle_choice_request(nonce: &str, seq: u64, id: &str) {
    if let Some(Execution { asked, calls, .. }) = executions().get_mut(nonce) {
        if let Some(at) = asked.iter().position(|(known, ..)| *known == seq) {
            let (_, _, request) = asked.remove(at);
            calls.retain(|(known, call)| known != id || !request.same(call));
        }
    }
}

struct Open(u64);

impl Drop for Open {
    fn drop(&mut self) {
        CHOICE_REQUESTS.send_if_modified(|requests| requests.live.remove(&self.0).is_some());
    }
}

pub fn permission_channels(provider: &str) -> Vec<u64> {
    CHOICE_REQUESTS
        .borrow()
        .live
        .values()
        .filter(|p| p.provider == provider)
        .map(|p| p.channel)
        .collect()
}

pub fn permission(
    provider: &str,
    channel: u64,
    preferred: Option<&str>,
) -> Option<(String, (u64, String, ChoiceRequest))> {
    let requests = CHOICE_REQUESTS.borrow();
    let (&seq, p) = requests
        .live
        .iter()
        .filter(|(_, p)| p.provider == provider && p.channel == channel)
        .min_by_key(|(_, p)| Some(p.id.as_str()) != preferred)?;
    Some((p.nonce.clone(), (seq, p.id.clone(), p.question.clone())))
}

pub fn decide(
    nonce: &str,
    seq: u64,
    id: &str,
    answer: Value,
) -> Option<tokio::sync::mpsc::Receiver<bool>> {
    let mut pending = None;
    CHOICE_REQUESTS.send_if_modified(|requests| {
        let same = |p: &Pending| p.nonce == nonce && p.id == id;
        if requests.live.get(&seq).is_some_and(same) {
            pending = requests.live.remove(&seq);
        }
        pending.is_some()
    });
    let (receipt, written) = tokio::sync::mpsc::channel(1);
    pending?.sender.send((answer, receipt)).ok()?;
    Some(written)
}

pub(super) struct Permission {
    id: String,
    started: DateTime<Utc>,
    proof: Option<([u8; 32], String)>,
}

impl Permission {
    pub(super) fn receive(
        headers: &axum::http::HeaderMap,
        published: DateTime<Utc>,
        ctx: &BindingContext,
        session: &str,
        payload: &Value,
    ) -> Option<Self> {
        use crate::services::platform::private_file::open_private;
        use std::io::Read;
        let get = |name: &str| headers.get(name)?.to_str().ok();
        let attempt = get(receipt::RELAY_REQUEST_ID_HEADER)?.to_owned();
        let Some(header) = headers.get(receipt::QUESTION) else {
            return Some(Self {
                started: published,
                id: uuid::Uuid::new_v4().to_string(),
                proof: None,
            });
        };
        let wire = header.to_str().ok()?;
        let (uuid, at) = wire.split_once('/')?;
        let uuid = uuid::Uuid::parse_str(uuid).ok()?;
        let started = at.parse::<DateTime<Utc>>().ok()?;
        if started < ctx.created_at
            || started > published
            || Utc::now() - started > chrono::Duration::seconds(receipt::LIFETIME as i64)
        {
            return None;
        }
        let path = context_path(&ctx.provider, &ctx.execution_nonce)
            .ok()?
            .with_extension(format!("{uuid}.key"));
        let mut key = [0; 32];
        open_private(&path).ok()?.read_exact(&mut key).ok()?;
        Some(Self {
            started,
            id: receipt::identity(wire, session, get(BINDING_HEADER)?, payload),
            proof: Some((key, attempt)),
        })
    }

    fn reply(&self, input: &Value, answer: Value) -> Option<Value> {
        if answer.is_array() {
            return match &self.proof {
                Some((key, attempt)) => {
                    let signed = receipt::proof(key, &self.id, attempt, &answer);
                    Some(serde_json::json!({"selected":answer,"proof":signed.to_string()}))
                }
                None => receipt::selection(input, answer),
            };
        }
        let allow = answer == "allow";
        Some(match &self.proof {
            None => receipt::decision(allow),
            Some((key, attempt)) => {
                Value::String(receipt::proof(key, &self.id, attempt, allow).to_string())
            }
        })
    }
}

pub(super) async fn ask(
    ctx: &BindingContext,
    channel: u64,
    p: Value,
    live: Permission,
    current: impl Fn() -> bool,
) -> Option<Value> {
    use serde_json::json;
    let nonce = &ctx.execution_nonce;
    let Some(name) = p["tool_name"].as_str().filter(|n| !n.is_empty()) else {
        return Some(json!({}));
    };
    let input = &p["tool_input"];
    let agent = p["agent_id"].as_str();
    if !current()
        || !input.is_object()
        || (!p["agent_id"].is_null() && agent.is_none_or(str::is_empty))
    {
        return Some(json!({}));
    }
    let question = if name == "AskUserQuestion" {
        receipt::multiple(&p)?
    } else {
        ChoiceRequest::approval(
            name,
            input,
            p["agent_type"].as_str().unwrap_or_default(),
            p["permission_reason"]
                .as_str()
                .or_else(|| p["permission_reason"]["message"].as_str()),
            Some("allow".into()),
            Some("deny".into()),
        )
    };
    let unanswered = || match ctx.provider.as_str() {
        "codex" if current() => live.reply(input, "deny".into()),
        _ => Some(json!({})),
    };
    let (sender, mut rx) = tokio::sync::oneshot::channel();
    let open = Open(SEQ.fetch_add(1, Ordering::Relaxed));
    let mut stopped = false;
    let call = permission_call(nonce, &p);
    if !CHOICE_REQUESTS.send_if_modified(|requests| {
        stopped = requests
            .stopped
            .get(&(nonce.to_owned(), agent.map(str::to_owned)))
            .is_some_and(|at| *at >= live.started);
        if let Some(at) = requests.expired.get(&call).copied()
            && at >= live.started
        {
            requests.expired.insert(live.id.clone(), at);
            stopped = true;
        }
        if stopped || requests.live.values().any(|p| p.id == live.id) {
            return false;
        }
        requests.live.insert(
            open.0,
            Pending {
                provider: ctx.provider.clone(),
                channel,
                id: live.id.clone(),
                call,
                started: live.started,
                nonce: nonce.to_owned(),
                agent: p["agent_id"].clone(),
                question,
                sender,
            },
        );
        true
    }) {
        return if stopped { unanswered() } else { None };
    }
    loop {
        tokio::select! {
            answer = &mut rx => {
                if let Ok((answer, receipt)) = answer && current() {
                    let reply = live.reply(input, answer);
                    let _ = receipt.try_send(reply.is_some());
                    return reply;
                }
                break;
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => if !current() { break; }
        }
    }
    unanswered()
}
