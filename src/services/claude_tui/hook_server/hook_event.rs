use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

pub use crate::services::agent_protocol::choice::{CHOICE_REQUESTS, ChoiceRequest};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::HookEventKind;
use crate::services::tui_prompt_dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, decode_binding_header,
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

const KEPT_ANSWERS: usize = 64;

static SEQ: AtomicU64 = AtomicU64::new(1);
static EXECUTIONS: LazyLock<Mutex<HashMap<String, Execution>>> = LazyLock::new(Default::default);

impl ChoiceRequest {
    fn read(tool: &str, input: &Value) -> Option<Self> {
        if tool != "AskUserQuestion" {
            let fields = input.as_object()?;
            let target = match tool {
                "Bash" => fields.get("command"),
                "Edit" | "Write" | "Read" => fields.get("file_path"),
                "WebFetch" => fields.get("url"),
                _ if tool.starts_with("mcp__") && fields.len() == 1 => fields.values().next(),
                _ => None,
            }?;
            return Some(Self::Permission(tool.into(), target.as_str()?.into()));
        }
        Self::single(input, "label")
    }
}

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
}

impl Execution {
    fn retire(&mut self, agent: Option<&str>) -> bool {
        self.calls.retain(|(_, t)| t.agent.as_deref() != agent);
        self.asked.retain(|(_, _, t)| t.agent.as_deref() != agent);
        self.answers
            .retain(|(_, _, owner, _)| owner.as_deref() != agent);
        self.calls.is_empty() && self.asked.is_empty() && self.answers.is_empty()
    }
}

fn executions() -> std::sync::MutexGuard<'static, HashMap<String, Execution>> {
    EXECUTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn note_choice_hook(nonce: &str, kind: &HookEventKind, payload: &Value) {
    use std::hash::BuildHasher;
    static INPUTS: LazyLock<std::hash::RandomState> = LazyLock::new(std::hash::RandomState::new);
    let agent = payload["agent_id"].as_str();
    if !payload["agent_id"].is_null() && agent.is_none_or(str::is_empty) {
        return;
    }
    let root = agent.is_none();
    let mut executions = executions();
    if (*kind == HookEventKind::Stop && root) || (*kind == HookEventKind::SubagentStop && !root) {
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, p| p.nonce != nonce || p.agent.as_str() != agent);
        if executions.get_mut(nonce).is_some_and(|e| e.retire(agent)) {
            executions.remove(nonce);
        }
        CHOICE_REQUESTS.send_modify(|version| *version += 1);
        return;
    }
    let Some(name) = payload["tool_name"].as_str() else {
        return;
    };
    let input = &payload["tool_input"];
    let tool = || {
        Some(Tool {
            detail: ChoiceRequest::read(name, input)?,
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
            execution.calls.push((id.to_owned(), tool));
        }
        (HookEventKind::PermissionRequest, _) => {
            let Some(tool) = tool() else { return };
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            execution.asked.push((seq, id.map(str::to_owned), tool));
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
                ChoiceRequest::Permission(tool, _) if name == tool => Value::Null,
                _ => return,
            };
            if let Some(seq) = seq {
                if execution.answers.len() == KEPT_ANSWERS {
                    execution.answers.remove(0);
                }
                execution.answers.push((seq, id, call.agent, answer));
            }
        }
        _ => return,
    }
    drop(executions);
    CHOICE_REQUESTS.send_modify(|version| *version += 1);
}

pub fn choice_request(
    nonce: &str,
    shown: impl Fn(&ChoiceRequest) -> bool,
) -> Option<(u64, String, ChoiceRequest, Option<String>)> {
    let executions = executions();
    let Execution { asked, calls, .. } = executions.get(nonce)?;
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
    if !execution.calls.iter().any(|(known, _)| *known == id) {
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

struct Pending {
    channel: u64,
    nonce: String,
    agent: Value,
    question: ChoiceRequest,
    sender: tokio::sync::oneshot::Sender<bool>,
}

static LIVE: LazyLock<Mutex<std::collections::BTreeMap<u64, Pending>>> =
    LazyLock::new(Default::default);

struct Open(u64);

impl Drop for Open {
    fn drop(&mut self) {
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
        CHOICE_REQUESTS.send_modify(|n| *n += 1);
    }
}

pub fn permission_channels() -> Vec<u64> {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .map(|p| p.channel)
        .collect()
}

pub fn permission_open(nonce: &str) -> bool {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|p| p.nonce == nonce)
}

pub fn permission(channel: u64) -> Option<(u64, String, ChoiceRequest)> {
    let live = LIVE.lock().ok()?;
    let (&seq, p) = live.iter().find(|(_, p)| p.channel == channel)?;
    Some((seq, p.nonce.clone(), p.question.clone()))
}

pub fn decide(nonce: &str, seq: u64, allow: bool) -> bool {
    let Ok(mut live) = LIVE.lock() else {
        return false;
    };
    if !live.get(&seq).is_some_and(|p| p.nonce == nonce) {
        return false;
    }
    live.remove(&seq)
        .is_some_and(|p| p.sender.send(allow).is_ok())
}

pub(super) async fn ask(ctx: BindingContext, channel: u64, p: Value) -> Value {
    use serde_json::json;
    let nonce = &ctx.execution_nonce;
    let current = || {
        !crate::services::session_host::execution_detached(nonce)
            && !crate::services::session_host::execution_closing(nonce)
            && super::observation_ingress::current_context("claude", &ctx)
    };
    let Some(name) = p["tool_name"].as_str().filter(|n| !n.is_empty()) else {
        return json!({});
    };
    let input = &p["tool_input"];
    if !current() || !input.is_object() {
        return json!({});
    }
    let who = p["agent_type"]
        .as_str()
        .or_else(|| p["agent_id"].as_str())
        .unwrap_or("");
    let reason = p["permission_reason"]
        .as_str()
        .unwrap_or("Claude가 실행 전에 확인을 요청했어요.");
    let who: String = who
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(*c, '-' | '_' | '.'))
        .collect();
    let detail = format!("{who} {name} · {reason}\n{input}");
    let question = ChoiceRequest::Approval {
        detail,
        allow: (name != "Bash"
            || input["command"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()))
        .then(|| "allow".into()),
        deny: Some("deny".into()),
    };
    let (sender, mut rx) = tokio::sync::oneshot::channel();
    let open = Open(SEQ.fetch_add(1, Ordering::Relaxed));
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).insert(
        open.0,
        Pending {
            channel,
            nonce: nonce.clone(),
            agent: p["agent_id"].clone(),
            question,
            sender,
        },
    );
    CHOICE_REQUESTS.send_modify(|n| *n += 1);
    loop {
        tokio::select! {
            answer = &mut rx => {
                if let Ok(allow) = answer && current() {
                    let behavior = if allow { "allow" } else { "deny" };
                    return json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":behavior}}});
                }
                break;
            }
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => if !current() { break; }
        }
    }
    json!({})
}
