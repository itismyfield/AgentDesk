//! ACP v1 message shapes AgentDesk sends to and reads from `agy acp`.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::dialect::Dialect;
use super::protocol::{ToolCall, native_command};

pub(super) const PROTOCOL_VERSION: u64 = 1;

/// What `initialize` told us about the agent; unknown capabilities stay unread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Agent {
    pub system_prompt_append: bool,
    pub version: Option<String>,
}

pub(super) fn initialize_params() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
        "clientInfo": {"name": "agentdesk", "version": env!("CARGO_PKG_VERSION")},
    })
}

/// A protocol version other than 1 is refused; v2 is out of scope.
pub(super) fn parse_initialize(result: &Value) -> Result<Agent, String> {
    let version = result.get("protocolVersion").and_then(Value::as_u64);
    if version != Some(PROTOCOL_VERSION) {
        return Err(format!(
            "agy acp speaks ACP protocol version {}, AgentDesk supports only {PROTOCOL_VERSION}",
            result.get("protocolVersion").unwrap_or(&Value::Null)
        ));
    }
    Ok(Agent {
        system_prompt_append: Dialect::of_agent(result).appends_system(result),
        version: result
            .pointer("/agentInfo/version")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

pub(super) fn new_session_params(cwd: &str, system_append: Option<&str>) -> Value {
    open_params(Dialect::Agy, cwd, system_append)
}

pub(super) fn open_params(dialect: Dialect, cwd: &str, system_append: Option<&str>) -> Value {
    let mut params = json!({"cwd": cwd, "mcpServers": []});
    dialect.open_session(&mut params, system_append);
    params
}

/// Session ids are opaque strings; no UUID shape is assumed.
pub(super) fn parse_session_id(result: &Value) -> Result<String, String> {
    result
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "agy acp session/new returned no sessionId".to_string())
}

pub(super) fn system_hash(text: &str) -> blake3::Hash {
    blake3::hash(text.as_bytes())
}

pub(super) fn foreground_prompt(
    session: &str,
    text: &str,
    system: Option<&str>,
    applied: Option<blake3::Hash>,
    envelope: fn(&str, &str) -> String,
) -> (Value, Option<blake3::Hash>) {
    if let Some((system, hash)) = system
        .map(|s| (s, system_hash(s)))
        .filter(|(_, hash)| Some(*hash) != applied)
    {
        (prompt_params(session, &envelope(system, text)), Some(hash))
    } else {
        (prompt_params(session, text), None)
    }
}

pub(super) fn prompt_params(session: &str, text: &str) -> Value {
    json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]})
}

/// The `session/cancel` notification; agy still answers the open prompt with `cancelled`.
pub(super) fn cancel_notification(session: &str) -> Value {
    super::rpc::notification("session/cancel", json!({"sessionId": session}))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Other(String),
}

impl StopReason {
    pub(super) fn completed(&self) -> bool {
        matches!(
            self,
            Self::EndTurn | Self::MaxTokens | Self::MaxTurnRequests
        )
    }
}

pub(super) fn parse_stop_reason(result: &Value) -> StopReason {
    match result
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("")
    {
        "end_turn" => StopReason::EndTurn,
        "max_tokens" => StopReason::MaxTokens,
        "max_turn_requests" => StopReason::MaxTurnRequests,
        "refusal" => StopReason::Refusal,
        "cancelled" => StopReason::Cancelled,
        other => StopReason::Other(other.to_owned()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Update {
    Text(String),
    Thought,
    ToolProgress,
    ToolCall {
        id: Option<String>,
        title: String,
        input: String,
    },
    ToolResult {
        id: Option<String>,
        content: String,
        is_error: bool,
    },
    /// Plans, commands, modes, config, usage: diagnostic only in this slice.
    Other,
}

pub(super) const TOOL_TEXT_BYTES: usize = 2000;

pub(super) enum SessionUpdate<'a> {
    Text(String, Option<&'a str>),
    Thought(String),
    Tool(&'a Value),
    Usage(&'a Value),
    Config(&'a Value),
    Plan(&'a Value),
    Other,
}

impl SessionUpdate<'_> {
    pub(super) fn is_progress(&self) -> bool {
        matches!(
            self,
            Self::Text(..) | Self::Thought(_) | Self::Tool(_) | Self::Usage(_)
        )
    }
}

pub(super) fn session_update<'a>(params: &'a Value, session: &str) -> Option<SessionUpdate<'a>> {
    if params.get("sessionId")?.as_str()? != session {
        return None;
    }
    let update = params.get("update")?;
    Some(match update["sessionUpdate"].as_str()? {
        "agent_message_chunk" => SessionUpdate::Text(
            flatten_content(&update["content"]),
            update["messageId"].as_str(),
        ),
        "agent_thought_chunk" => SessionUpdate::Thought(flatten_content(&update["content"])),
        "tool_call" | "tool_call_update" => SessionUpdate::Tool(update),
        "usage_update" => SessionUpdate::Usage(update),
        "config_option_update" => SessionUpdate::Config(update),
        "plan" => SessionUpdate::Plan(&update["entries"]),
        _ => SessionUpdate::Other,
    })
}

pub(super) fn tool_open(new_call: bool, status: Option<&str>) -> Option<bool> {
    match status {
        Some("completed" | "failed" | "cancelled" | "canceled") => Some(false),
        Some("pending" | "in_progress") => Some(true),
        _ => new_call.then_some(true),
    }
}

pub(super) fn stream_update(
    update: SessionUpdate<'_>,
    executing: &mut HashSet<String>,
) -> Option<Update> {
    let update = match update {
        SessionUpdate::Text(text, _) => return Some(Update::Text(text)),
        SessionUpdate::Thought(_) => return Some(Update::Thought),
        SessionUpdate::Tool(update) => update,
        _ => return Some(Update::Other),
    };
    let field = |key: &str| update.get(key).unwrap_or(&Value::Null);
    let id = field("toolCallId").as_str().map(str::to_owned);
    let call = ToolCall::from_update(update);
    if call.kind == Some("execute") {
        executing.insert(call.id.to_owned());
    }
    Some(match field("sessionUpdate").as_str().unwrap_or("") {
        "tool_call" => {
            let title = field("title").as_str().or(field("kind").as_str());
            let input = bounded(&field("rawInput").to_string());
            Update::ToolCall {
                id,
                title: title.unwrap_or("tool").to_owned(),
                input,
            }
        }
        "tool_call_update" => match field("status").as_str() {
            Some("completed" | "failed") => {
                let settled = executing.remove(call.id);
                let kind = call.kind.or(settled.then_some("execute"));
                let native = native_command(&ToolCall { kind, ..call });
                let output = native.output.filter(|output| {
                    native.kind.as_deref() == Some("execute") && !output.is_empty()
                });
                Update::ToolResult {
                    id,
                    content: match output {
                        Some(output) => bounded_tail(&output),
                        None => bounded(&flatten_content(field("content"))),
                    },
                    is_error: native.status.as_deref() == Some("failed"),
                }
            }
            _ => Update::ToolProgress,
        },
        _ => Update::Other,
    })
}

fn flatten_content(content: &Value) -> String {
    match content {
        Value::Array(items) => items.iter().map(flatten_content).collect(),
        Value::Object(map) => map
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| map.get("content").map(flatten_content))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

pub(super) fn bounded(text: &str) -> String {
    if text.len() <= TOOL_TEXT_BYTES {
        return text.to_owned();
    }
    let mut end = TOOL_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn bounded_tail(text: &str) -> String {
    if text.len() <= TOOL_TEXT_BYTES {
        return text.to_owned();
    }
    let marker = "…";
    let mut start = text.len() - (TOOL_TEXT_BYTES - marker.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{marker}{}", &text[start..])
}

/// D1 = A: pick `allow_once`, else `allow_always`; with neither, or while cancelling, cancel.
pub(super) fn permission_outcome(params: &Value, cancelling: bool) -> Value {
    let options = params.get("options").and_then(Value::as_array);
    let pick = |field: &str, wanted: &str| {
        let mut options = options.into_iter().flatten();
        let option =
            options.find(|option| option.get(field).and_then(Value::as_str) == Some(wanted));
        option.and_then(|option| option.get("optionId").cloned())
    };
    match pick("optionId", "exit-plan-bypass")
        .or_else(|| pick("kind", "allow_once"))
        .or_else(|| pick("kind", "allow_always"))
    {
        Some(option) if !cancelling => {
            json!({"outcome": {"outcome": "selected", "optionId": option}})
        }
        _ => json!({"outcome": {"outcome": "cancelled"}}),
    }
}
