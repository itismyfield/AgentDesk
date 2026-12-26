use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;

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

const KEPT_CALLS: usize = 64;

pub static CHOICE_REQUESTS: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));
static EXECUTIONS: LazyLock<Mutex<HashMap<String, Execution>>> = LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq)]
pub struct ChoiceRequest {
    pub seq: u64,
    pub id: Option<String>,
    pub tool: String,
    pub input: Value,
}

#[derive(Default)]
struct Execution {
    prompt: Value,
    calls: Vec<(String, String, Value)>,
    asked: Vec<(ChoiceRequest, bool)>,
    answers: Vec<(String, Value)>,
}

fn executions() -> std::sync::MutexGuard<'static, HashMap<String, Execution>> {
    EXECUTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

fn keep<T>(items: &mut Vec<T>, item: T) {
    if items.len() == KEPT_CALLS {
        items.remove(0);
    }
    items.push(item);
}

pub fn note_choice_hook(nonce: &str, kind: &HookEventKind, payload: &Value) {
    let subagent = payload["agent_id"].is_string();
    let mut executions = executions();
    if *kind == HookEventKind::Stop {
        executions.remove(nonce);
        return;
    }
    if !matches!(
        kind,
        HookEventKind::PreToolUse | HookEventKind::PermissionRequest | HookEventKind::PostToolUse
    ) {
        return;
    }
    let Some(tool) = payload["tool_name"].as_str() else {
        return;
    };
    let execution = executions.entry(nonce.to_owned()).or_default();
    if !subagent && execution.prompt != payload["prompt_id"] {
        *execution = Execution {
            prompt: payload["prompt_id"].clone(),
            ..Execution::default()
        };
    }
    let (id, input) = (payload["tool_use_id"].as_str(), &payload["tool_input"]);
    match (kind, id) {
        (HookEventKind::PreToolUse, Some(id)) => {
            execution.calls.retain(|(known, ..)| known != id);
            let call = (id.to_owned(), tool.to_owned(), input.clone());
            keep(&mut execution.calls, call);
        }
        (HookEventKind::PermissionRequest, _) => {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let request = ChoiceRequest {
                seq: SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                id: None,
                tool: tool.to_owned(),
                input: input.clone(),
            };
            keep(&mut execution.asked, (request, subagent));
        }
        (HookEventKind::PostToolUse, Some(id)) => {
            let call = execution.calls.iter().position(|(known, ..)| known == id);
            if let Some((id, tool, input)) = call.map(|at| execution.calls.remove(at)) {
                let same = |(asked, _): &(ChoiceRequest, bool)| {
                    asked.tool == tool && asked.input == input
                };
                if let Some(at) = execution.asked.iter().position(same) {
                    execution.asked.remove(at);
                }
                let answers = payload["tool_response"]["answers"].clone();
                keep(&mut execution.answers, (id, answers));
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
) -> Option<ChoiceRequest> {
    let executions = executions();
    let execution = executions.get(nonce)?;
    let mut matching = execution.asked.iter().filter(|(asked, _)| shown(asked));
    let (Some((asked, false)), None) = (matching.next(), matching.next()) else {
        return None;
    };
    let mut calls = execution
        .calls
        .iter()
        .filter(|(_, tool, input)| *tool == asked.tool && *input == asked.input);
    let id = match (calls.next(), calls.next()) {
        (Some((id, ..)), None) => Some(id.clone()),
        _ => None,
    };
    Some(ChoiceRequest {
        id,
        ..asked.clone()
    })
}

pub fn choice_answer(nonce: &str, id: &str) -> Option<Value> {
    let executions = executions();
    let answers = &executions.get(nonce)?.answers;
    let answer = answers.iter().find(|(known, _)| known == id);
    answer.map(|(_, answer)| answer.clone())
}

pub fn settle_choice_request(nonce: &str, seq: u64) {
    if let Some(execution) = executions().get_mut(nonce) {
        execution.asked.retain(|(asked, _)| asked.seq != seq);
    }
}
