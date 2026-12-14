use serde::{Deserialize, Serialize};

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
    pub queued_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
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
            queued_ms: None,
            waiting_ms: None,
            exec_ms: None,
            tokens: None,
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
