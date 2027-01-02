use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

pub use crate::services::agent_protocol::choice::{
    CHOICE_REQUESTS, ChoiceRequest, permission_end, permission_open,
};
use crate::services::agent_protocol::choice::{
    Pending, expire_pending, permission_call, stop_pending, stop_requests,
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
    detail: Option<ChoiceRequest>,
}

impl Tool {
    fn shown(&self, shown: impl Fn(&ChoiceRequest) -> bool) -> bool {
        self.detail.as_ref().is_some_and(shown)
    }

    fn same(&self, other: &Self) -> bool {
        self.agent == other.agent && self.input == other.input && self.detail == other.detail
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeptChoice(Value, String, Tool);

impl PartialEq for KeptChoice {
    fn eq(&self, other: &Self) -> bool {
        let stable = |t: &Tool| (t.agent.clone(), t.agent_type.clone(), t.detail.clone());
        (&self.0, &self.1, stable(&self.2)) == (&other.0, &other.1, stable(&other.2))
    }
}

struct Waiting {
    id: String,
    started: DateTime<Utc>,
    prompt: Value,
    tool: Tool,
    call: Option<String>,
    claimed: bool,
}

#[derive(Default)]
struct Execution {
    prompt: Value,
    prompt_at: DateTime<Utc>,
    waiting: Vec<Waiting>,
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
        empty && self.overflow.is_empty() && self.waiting.is_empty()
    }

    fn end(&mut self, at: DateTime<Utc>, over: impl Fn(&Waiting) -> bool) {
        let ended = self.waiting.extract_if(.., |w| over(w)).map(|w| w.id);
        stop_requests(&ended.collect::<Vec<_>>(), at);
    }

    fn rivals(&self, id: &str) -> impl Iterator<Item = &Waiting> {
        let own = self.waiting.iter().find(|w| w.id == id);
        let call = own.and_then(|w| Some((w.call.as_ref()?, &w.tool.agent)));
        self.waiting.iter().filter(move |w| {
            w.id != id && call.is_some() && call == w.call.as_ref().zip(Some(&w.tool.agent))
        })
    }

    fn bind(&mut self, nonce: &str) {
        for w in &mut self.waiting {
            let same = |t: &Tool| t.agent == w.tool.agent && t.input == w.tool.input;
            let mut matching = self.calls.iter().filter(|(_, call)| same(call));
            if w.call.is_none() {
                w.call = matching.next().map(|(id, _)| id.clone());
                w.call.take_if(|_| matching.next().is_some());
            }
            let own = |(id, t): &(String, Tool)| w.call.as_ref() == Some(id) && same(t);
            if w.prompt.is_null() && w.tool.agent.is_none() && self.calls.iter().any(own) {
                w.prompt = self.prompt.clone();
            }
        }
        self.end(Utc::now(), |w| {
            let over =
                |call| permission_end(&finished(nonce, w.tool.agent.as_deref(), call)).is_some();
            w.call.as_deref().is_some_and(over)
        });
        let late = self.waiting.iter().map(|w| w.id.clone());
        let late = late.filter(|id| self.rivals(id).any(|w| w.claimed));
        stop_requests(&late.collect::<Vec<_>>(), Utc::now());
    }

    fn bound(&self, id: &str) -> bool {
        self.waiting.iter().any(|w| w.id == id && w.call.is_some())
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

fn question_tool(payload: &Value) -> Option<Tool> {
    use std::hash::BuildHasher;
    static INPUTS: LazyLock<std::hash::RandomState> = LazyLock::new(std::hash::RandomState::new);
    let input = &payload["tool_input"];
    (payload["tool_name"] == "AskUserQuestion").then(|| Tool {
        detail: ChoiceRequest::single(input, "label"),
        input: INPUTS.hash_one(input),
        agent: payload["agent_id"].as_str().map(str::to_owned),
        agent_type: payload["agent_type"].as_str().unwrap_or("").into(),
    })
}

fn finished(nonce: &str, agent: Option<&str>, call: &str) -> String {
    format!("{nonce}/{}/{call}", agent.unwrap_or_default())
}

pub fn note_choice_hook(nonce: &str, kind: &HookEventKind, payload: &Value, at: DateTime<Utc>) {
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
        if executions.get_mut(nonce).is_some_and(|e| {
            e.end(at, |w| w.tool.agent.as_deref() == agent && w.started <= at);
            e.retire(agent)
        }) {
            executions.remove(nonce);
        }
        return;
    }
    if *kind == HookEventKind::PermissionDenied {
        drop(executions);
        expire_pending(nonce, payload, at);
        return;
    }
    if !payload["tool_name"].is_string() {
        return;
    }
    let tool = || question_tool(payload);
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
        let prompt = &payload["prompt_id"];
        execution.end(at, |w| {
            w.tool.agent.is_none() && w.prompt.is_string() && w.prompt != *prompt && w.started <= at
        });
        (execution.prompt, execution.prompt_at) = (prompt.clone(), at);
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
            execution.bind(nonce);
        }
        (HookEventKind::PermissionRequest, _) => {
            let Some(tool) = tool().filter(|t| t.detail.is_some()) else {
                return;
            };
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let lost = keep(&mut execution.asked, (seq, id.map(str::to_owned), tool));
            execution.overflow.extend(lost.map(|(_, _, t)| t.agent));
        }
        (HookEventKind::PostToolUse | HookEventKind::PostToolUseFailure, Some(id)) => {
            if payload["tool_name"] == "AskUserQuestion" {
                stop_requests(&[finished(nonce, agent, id)], at);
                execution.bind(nonce);
            }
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
                Some(ChoiceRequest::Question { title, .. }) => {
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
    let mut requests = asked.iter().filter(|(_, _, t)| t.shown(&shown));
    let mut matching = calls.iter().filter(|(_, t)| t.shown(&shown));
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
        .then(|| Some((*seq, id.clone(), asked.detail.clone()?, agent)))
        .flatten()
}

pub fn keep_choice_request(nonce: &str, id: &str) -> Option<KeptChoice> {
    let executions = executions();
    let Execution {
        prompt,
        calls,
        waiting,
        ..
    } = executions.get(nonce)?;
    if let Some(w) = waiting.iter().find(|w| w.id == id) {
        let call = w.call.clone()?;
        return Some(KeptChoice(w.prompt.clone(), call, w.tool.clone()));
    }
    let (_, tool) = calls.iter().find(|(known, _)| known == id)?;
    Some(KeptChoice(prompt.clone(), id.to_owned(), tool.clone()))
}

pub fn restore_question(nonce: &str, id: &str, kept: &KeptChoice) -> bool {
    let KeptChoice(prompt, call, _) = kept;
    let mut executions = executions();
    let Some(execution) = executions.get_mut(nonce) else {
        return false;
    };
    let mut waiting = execution.waiting.iter_mut();
    let known = |w: &&mut Waiting| w.id == id && w.call.as_ref().is_none_or(|c| c == call);
    let Some(w) = waiting
        .find(known)
        .filter(|w| w.call.is_none() || w.prompt.is_null() && !prompt.is_null())
    else {
        return false;
    };
    w.call = Some(call.clone());
    if w.prompt.is_null() {
        w.prompt = prompt.clone();
    }
    execution.bind(nonce);
    true
}

fn claim_question(nonce: &str, id: &str) -> bool {
    let mut executions = executions();
    let Some(execution) = executions.get_mut(nonce).filter(|e| e.bound(id)) else {
        return false;
    };
    if execution.rivals(id).any(|w| w.claimed) {
        return false;
    }
    let own = execution.waiting.iter_mut().filter(|w| w.id == id);
    own.for_each(|w| w.claimed = true);
    execution.bind(nonce);
    true
}

pub fn restore_choice_request(nonce: &str, KeptChoice(prompt, id, tool): KeptChoice) {
    let mut executions = executions();
    let execution = executions.entry(nonce.to_owned()).or_default();
    if execution.prompt.is_null() {
        execution.prompt = prompt;
    }
    if matches!(tool.detail, Some(ChoiceRequest::Question { .. }))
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
    let executions = executions();
    let bound = |p: &Pending| executions.get(&p.nonce).is_some_and(|e| e.bound(&p.id));
    let requests = CHOICE_REQUESTS.borrow();
    let (&seq, p) = requests
        .live
        .iter()
        .filter(|(_, p)| p.provider == provider && p.channel == channel)
        .filter(|(_, p)| !matches!(p.question, ChoiceRequest::Survey(_)) || bound(p))
        .min_by_key(|(_, p)| Some(p.id.as_str()) != preferred)?;
    Some((p.nonce.clone(), (seq, p.id.clone(), p.question.clone())))
}

pub fn decide(
    nonce: &str,
    seq: u64,
    id: &str,
    answer: Value,
) -> Option<tokio::sync::mpsc::Receiver<bool>> {
    let same = |p: &Pending| p.nonce == nonce && p.id == id;
    let asks = {
        let requests = CHOICE_REQUESTS.borrow();
        let p = requests.live.get(&seq).filter(|p| same(p))?;
        matches!(p.question, ChoiceRequest::Survey(_))
    };
    if asks && !claim_question(nonce, id) {
        return None;
    }
    let mut pending = None;
    CHOICE_REQUESTS.send_if_modified(|requests| {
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
    writes: bool,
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
        let writes = headers.contains_key(receipt::WRITTEN_ANSWERS);
        let Some(header) = headers.get(receipt::QUESTION) else {
            return Some(Self {
                started: published,
                id: uuid::Uuid::new_v4().to_string(),
                writes,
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
            writes,
            proof: Some((key, attempt)),
        })
    }

    fn enlist(&self, nonce: &str, p: &Value) -> bool {
        let Some(tool) = question_tool(p) else {
            return false;
        };
        let mut executions = executions();
        let execution = executions.entry(nonce.to_owned()).or_default();
        let replaced = tool.agent.is_none()
            && execution.prompt.is_string()
            && p["prompt_id"].is_string()
            && execution.prompt != p["prompt_id"]
            && self.started <= execution.prompt_at;
        if replaced {
            return false;
        }
        if !execution.waiting.iter().any(|w| w.id == self.id) {
            let call = p["tool_use_id"].as_str().filter(|id| !id.is_empty());
            let waiting = Waiting {
                id: self.id.clone(),
                started: self.started,
                prompt: p["prompt_id"].clone(),
                tool,
                call: call.map(str::to_owned),
                claimed: false,
            };
            keep(&mut execution.waiting, waiting);
        }
        execution.bind(nonce);
        true
    }

    fn answers(&self, input: &Value, picked: Value) -> Option<Value> {
        let reply = receipt::selection(input, picked.clone())?;
        let Some((key, attempt)) = &self.proof else {
            return Some(reply);
        };
        let selected = receipt::wire(picked);
        let signed = receipt::proof(key, &self.id, attempt, &selected);
        Some(serde_json::json!({"selected":selected,"proof":signed.to_string()}))
    }

    fn reply(&self, answer: Value) -> Option<Value> {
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
    let asks = name == "AskUserQuestion";
    let question = if asks {
        let survey = receipt::survey(input, live.writes);
        let survey = survey.filter(|q| q.iter().all(ChoiceRequest::whole_on_card));
        let Some(survey) = survey.filter(|_| live.enlist(nonce, &p)) else {
            return Some(json!({}));
        };
        ChoiceRequest::Survey(survey)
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
        "codex" if current() => live.reply("deny".into()),
        _ => Some(json!({})),
    };
    let (sender, mut rx) = tokio::sync::oneshot::channel();
    let open = Open(SEQ.fetch_add(1, Ordering::Relaxed));
    let (mut stopped, mut opened) = (false, false);
    let call = permission_call(nonce, &p);
    CHOICE_REQUESTS.send_if_modified(|requests| {
        stopped = requests
            .stopped
            .get(&(nonce.to_owned(), agent.map(str::to_owned)))
            .is_some_and(|at| *at >= live.started)
            || requests.stopped.contains_key(&(live.id.clone(), None));
        let ended = requests.end_call(&live.id, &call, live.started);
        stopped |= ended;
        if stopped || requests.live.values().any(|p| p.id == live.id) {
            return ended;
        }
        requests
            .calls
            .insert(live.id.clone(), (call.clone(), live.started));
        requests.live.insert(
            open.0,
            Pending {
                provider: ctx.provider.clone(),
                channel,
                id: live.id.clone(),
                call: call.clone(),
                started: live.started,
                nonce: nonce.to_owned(),
                agent: p["agent_id"].clone(),
                question,
                sender,
            },
        );
        opened = true;
        true
    });
    if !opened {
        return if stopped { unanswered() } else { None };
    }
    loop {
        tokio::select! {
            answer = &mut rx => {
                if let Ok((answer, receipt)) = answer && current() {
                    let reply = if asks {
                        live.answers(input, answer)
                    } else {
                        live.reply(answer)
                    };
                    let mut sent = false;
                    CHOICE_REQUESTS.send_if_modified(|requests| {
                        let ended = requests.end_call(&live.id, &call, live.started);
                        sent = requests.end(&live.id).is_none();
                        if sent {
                            requests.calls.remove(&live.id);
                            let _ = receipt.try_send(reply.is_some());
                        }
                        ended
                    });
                    if sent {
                        return reply;
                    }
                }
                break;
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => if !current() { break; }
        }
    }
    unanswered()
}
