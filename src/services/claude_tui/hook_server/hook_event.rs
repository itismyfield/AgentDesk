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

#[derive(Clone, PartialEq)]
pub enum ChoiceRequest {
    Bash(String),
    Edit(String),
    Question {
        title: String,
        options: Vec<(String, String)>,
    },
}

impl ChoiceRequest {
    fn read(tool: &str, input: &Value) -> Option<Self> {
        match tool {
            "Bash" => Some(Self::Bash(input["command"].as_str()?.into())),
            "Edit" => Some(Self::Edit(input["file_path"].as_str()?.into())),
            "AskUserQuestion" => {
                let [question] = input["questions"].as_array()?.as_slice() else {
                    return None;
                };
                let options = question["options"].as_array()?;
                if question["multiSelect"] == true || !(1..=9).contains(&options.len()) {
                    return None;
                }
                let option = |it: &Value| {
                    Some((
                        it["label"].as_str()?.into(),
                        it["description"].as_str().unwrap_or_default().into(),
                    ))
                };
                Some(Self::Question {
                    title: question["question"].as_str()?.into(),
                    options: options.iter().map(option).collect::<Option<_>>()?,
                })
            }
            _ => None,
        }
    }
}

#[derive(PartialEq)]
struct Tool {
    root: bool,
    input: u64,
    detail: ChoiceRequest,
}

#[derive(Default)]
struct Execution {
    prompt: Value,
    calls: Vec<(String, Tool)>,
    asked: Vec<(u64, Option<String>, Tool)>,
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
    use std::hash::BuildHasher;
    static INPUTS: LazyLock<std::hash::RandomState> = LazyLock::new(std::hash::RandomState::new);
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let root = !payload["agent_id"].is_string();
    if *kind == HookEventKind::Stop && root {
        if executions().remove(nonce).is_some() {
            CHOICE_REQUESTS.send_modify(|version| *version += 1);
        }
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
            root,
        })
    };
    let mut executions = executions();
    let execution = executions.entry(nonce.to_owned()).or_default();
    if root && execution.prompt != payload["prompt_id"] {
        *execution = Execution {
            prompt: payload["prompt_id"].clone(),
            ..Execution::default()
        };
    }
    let id = payload["tool_use_id"].as_str().filter(|id| !id.is_empty());
    match (kind, id) {
        (HookEventKind::PreToolUse, Some(id)) => {
            let Some(tool) = tool() else { return };
            execution.calls.retain(|(known, _)| known != id);
            execution.answers.retain(|(known, _)| known != id);
            keep(&mut execution.calls, (id.to_owned(), tool));
        }
        (HookEventKind::PermissionRequest, _) => {
            let Some(tool) = tool() else { return };
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            keep(&mut execution.asked, (seq, id.map(str::to_owned), tool));
        }
        (HookEventKind::PostToolUse, Some(id)) => {
            let Some(at) = execution
                .calls
                .iter()
                .position(|(known, call)| known == id && call.root == root)
            else {
                return;
            };
            let (id, call) = execution.calls.remove(at);
            execution.asked.retain(|(_, _, asked)| *asked != call);
            let answer = match (&call.detail, name) {
                (ChoiceRequest::Question { title, .. }, "AskUserQuestion") => {
                    payload["tool_response"]["answers"][title].clone()
                }
                (ChoiceRequest::Bash(_), "Bash") | (ChoiceRequest::Edit(_), "Edit") => Value::Null,
                _ => return,
            };
            if root {
                keep(&mut execution.answers, (id, answer));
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
) -> Option<(u64, String, ChoiceRequest)> {
    let executions = executions();
    let execution = executions.get(nonce)?;
    let mut requests = execution
        .asked
        .iter()
        .filter(|(_, _, tool)| shown(&tool.detail));
    let mut calls = execution
        .calls
        .iter()
        .filter(|(_, tool)| shown(&tool.detail));
    let (seq, expected, asked) = requests.next()?;
    let (id, call) = calls.next()?;
    (asked.root
        && asked == call
        && expected.as_ref().is_none_or(|expected| expected == id)
        && requests.next().is_none()
        && calls.next().is_none())
    .then(|| (*seq, id.clone(), asked.detail.clone()))
}

pub fn choice_answer(nonce: &str, id: &str) -> Option<Value> {
    let executions = executions();
    let (_, answer) = executions
        .get(nonce)?
        .answers
        .iter()
        .find(|(known, _)| known == id)?;
    Some(answer.clone())
}

pub fn settle_choice_request(nonce: &str, seq: u64) {
    if let Some(execution) = executions().get_mut(nonce) {
        execution.asked.retain(|(asked, ..)| *asked != seq);
    }
}
