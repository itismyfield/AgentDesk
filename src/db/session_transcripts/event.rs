use crate::utils::format::is_no_reply_only;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NO_REPLY_RESULT_STATUS: &str = "no_reply";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTranscriptEventKind {
    User,
    Assistant,
    Thinking,
    ToolUse,
    ToolResult,
    Result,
    Error,
    Task,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTranscriptEvent {
    pub kind: SessionTranscriptEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    /// Milliseconds since the opener of the provider run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<serde_json::Number>,
}

impl SessionTranscriptEvent {
    pub fn new(kind: SessionTranscriptEventKind) -> Self {
        Self {
            kind,
            tool_name: None,
            summary: None,
            content: String::new(),
            status: None,
            is_error: false,
            span_id: None,
            parent_span_id: None,
            offset_ms: None,
            exec_ms: None,
            tokens: None,
            queued_ms: None,
            waiting_ms: None,
            model: None,
            cost_usd: None,
        }
    }

    pub fn redacted_thinking() -> Self {
        Self {
            status: Some("info".to_string()),
            ..Self::new(SessionTranscriptEventKind::Thinking)
        }
    }

    pub fn append(events: &mut Vec<Self>, event: Self) {
        use SessionTranscriptEventKind::{Error, Result, System, Task, Thinking};

        if !event.content.trim().is_empty()
            || [event.summary.as_deref(), event.tool_name.as_deref()]
                .into_iter()
                .flatten()
                .any(|value| !value.trim().is_empty())
            || matches!(event.kind, Thinking | Result | Error | Task | System)
        {
            events.push(event);
        }
    }
}

pub struct FinalMessage<'a> {
    pub text: &'a str,
    pub result_event_index: usize,
    pub assistant_event_index: Option<usize>,
}

pub fn headless_final_message<'a>(provider: &str, events: &'a Value) -> Option<FinalMessage<'a>> {
    let events = events.as_array()?;
    let is = |event: &Value, kind: &str| event.get("kind").and_then(Value::as_str) == Some(kind);
    let mut results = events.iter().enumerate().filter(|(_, event)| is(event, "result"));
    let (index, result) = results.next()?;
    if results.next().is_some()
        || events.iter().any(|event| is(event, "error"))
        || events[index + 1..]
            .iter()
            .any(|event| {
                is(event, "user")
                    || is(event, "assistant")
                    || provider == "codex" && (is(event, "tool_use") || is(event, "tool_result"))
            })
    {
        return None;
    }
    let valid_status = match provider {
        "antigravity" => valid_result_status(result, true),
        "claude" | "codex" => valid_result_status(result, false),
        _ => false,
    };
    let text = result.get("content").and_then(Value::as_str)?;
    if !valid_status
        || !nonerror(result)
        || text.trim().is_empty()
        || is_no_reply_only(text)
    {
        return None;
    }

    if provider != "codex" {
        return Some(FinalMessage {
            text,
            result_event_index: index,
            assistant_event_index: None,
        });
    }

    let before_result = &events[..index];
    let (assistant_index, assistant) = before_result.iter().enumerate().rfind(|(_, event)| {
        ["assistant", "user", "tool_use", "tool_result"]
            .iter()
            .any(|kind| is(event, kind))
    })?;
    let answer = successful_assistant_text(assistant)?.trim();
    if answer.is_empty() || is_no_reply_only(answer) {
        return None;
    }
    if answer != text.trim() {
        let turn_start = before_result
            .iter()
            .rposition(|event| is(event, "user"))
            .map_or(0, |i| i + 1);
        let combined = before_result[turn_start..]
            .iter()
            .filter(|event| is(event, "assistant"))
            .try_fold(String::new(), |mut combined, event| {
                combined.push_str(successful_assistant_text(event)?);
                Some(combined)
            })?;
        if combined.trim() != text.trim() {
            return None;
        }
    }
    Some(FinalMessage {
        text: answer,
        result_event_index: index,
        assistant_event_index: Some(assistant_index),
    })
}

fn successful_assistant_text(event: &Value) -> Option<&str> {
    if event.get("kind").and_then(Value::as_str) != Some("assistant")
        || !valid_result_status(event, true)
        || !nonerror(event)
    {
        return None;
    }
    event.get("content").and_then(Value::as_str)
}

fn valid_result_status(event: &Value, allow_missing: bool) -> bool {
    match event.get("status") {
        None | Some(Value::Null) => allow_missing,
        Some(status) => status.as_str() == Some("success"),
    }
}

fn nonerror(event: &Value) -> bool {
    event.get("is_error").is_none_or(|value| value.as_bool() == Some(false))
}
