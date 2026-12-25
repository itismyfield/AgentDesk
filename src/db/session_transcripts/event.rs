use crate::utils::format::is_no_reply_only;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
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

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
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
    pub result_event_index: Option<usize>,
    pub assistant_event_index: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerAbsenceReason {
    NotCompleted,
    RecordMissing,
    RecordMismatch,
    ResultMissing,
    ResultAmbiguous,
    ResultUnverified,
    ErrorResultEvent,
    NoReply,
}

pub fn headless_final_message<'a>(
    provider: &str,
    events: &'a Value,
) -> Result<FinalMessage<'a>, AnswerAbsenceReason> {
    use AnswerAbsenceReason::{
        ErrorResultEvent, NoReply, ResultAmbiguous, ResultMissing, ResultUnverified,
    };
    let events = events.as_array().ok_or(ResultMissing)?;
    let is = |event: &Value, kind: &str| event.get("kind").and_then(Value::as_str) == Some(kind);
    let mut results = events
        .iter()
        .enumerate()
        .filter(|(_, event)| is(event, "result"));
    let Some((index, result)) = results.next() else {
        if provider != "claude" {
            return Err(ResultMissing);
        }
        let (index, text) = last_successful_reply(events)
            .filter(|(_, text)| !text.trim().is_empty())
            .ok_or(ResultMissing)?;
        if is_no_reply_only(text) {
            return Err(NoReply);
        }
        return Ok(FinalMessage {
            text,
            result_event_index: None,
            assistant_event_index: Some(index),
        });
    };
    if results.next().is_some()
        || events[index + 1..].iter().any(|event| {
            is(event, "error")
                || is(event, "user")
                || is(event, "assistant")
                || provider == "codex" && (is(event, "tool_use") || is(event, "tool_result"))
        })
    {
        return Err(ResultAmbiguous);
    }
    let valid_status = match provider {
        "antigravity" => valid_result_status(result, true),
        "claude" | "codex" => valid_result_status(result, false),
        _ => false,
    };
    if result.get("status").and_then(Value::as_str) == Some("no_reply") {
        return Err(NoReply);
    }
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        return Err(ErrorResultEvent);
    }
    if !valid_status || !nonerror(result) {
        return Err(ResultUnverified);
    }
    let text = (result.get("content").and_then(Value::as_str))
        .filter(|text| !text.trim().is_empty())
        .ok_or(ResultMissing)?;
    if is_no_reply_only(text) {
        return Err(NoReply);
    }

    if provider != "codex" {
        return Ok(FinalMessage {
            text,
            result_event_index: Some(index),
            assistant_event_index: None,
        });
    }

    let before_result = &events[..index];
    let (assistant_index, answer) = last_successful_reply(before_result).ok_or(ResultUnverified)?;
    let answer = answer.trim();
    if answer.is_empty() {
        return Err(ResultMissing);
    }
    if is_no_reply_only(answer) {
        return Err(NoReply);
    }
    if answer != text.trim() {
        let turn_start = before_result
            .iter()
            .rposition(|event| is(event, "user"))
            .map_or(0, |i| i + 1);
        let remaining = before_result[turn_start..]
            .iter()
            .filter(|event| is(event, "assistant"))
            .try_fold(text, |rest, event| {
                rest.strip_prefix(successful_assistant_text(event)?)
            });
        if remaining != Some("") {
            return Err(ResultUnverified);
        }
    }
    Ok(FinalMessage {
        text: answer,
        result_event_index: Some(index),
        assistant_event_index: Some(assistant_index),
    })
}

fn last_successful_reply(events: &[Value]) -> Option<(usize, &str)> {
    let (index, last) = events.iter().enumerate().rfind(|(_, event)| {
        matches!(
            event.get("kind").and_then(Value::as_str),
            Some("assistant" | "user" | "tool_use" | "tool_result" | "error")
        )
    })?;
    successful_assistant_text(last).map(|text| (index, text))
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
    event
        .get("is_error")
        .is_none_or(|value| value.as_bool() == Some(false))
}
