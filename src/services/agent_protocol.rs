use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::OnceLock;

pub(crate) mod claude_record;
mod handoff_kind;
pub use handoff_kind::RuntimeHandoffKind;

pub const DEFAULT_ALLOWED_TOOLS: &[&str] = &[
    "Bash",
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "Task",
    "TaskOutput",
    "TaskStop",
    "WebFetch",
    "WebSearch",
    "NotebookEdit",
    "Skill",
    "TaskCreate",
    "TaskGet",
    "TaskUpdate",
    "TaskList",
    "Monitor",
    "BashOutput",
    "KillBash",
    "SlashCommand",
    "AskUserQuestion",
    "EnterPlanMode",
    "ExitPlanMode",
];

enum_labels!(
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum TaskNotificationKind {
        Subagent => "subagent",
        Background => "background",
        MonitorAutoTurn => "monitor_auto_turn",
    }
    pub fn as_str(self) -> &'static str
);

impl TaskNotificationKind {
    pub fn from_label(value: &str) -> Option<Self> {
        match value {
            "subagent" => Some(Self::Subagent),
            "background" => Some(Self::Background),
            "monitor_auto_turn" => Some(Self::MonitorAutoTurn),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeHandoff {
    ClaudeTui {
        transcript_path: String,
        tmux_session_name: String,
        last_offset: u64,
        turn_read: Option<TurnReadSource>,
    },
    CodexTui {
        rollout_path: String,
        thread_id: Option<String>,
        tmux_session_name: String,
        last_offset: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnReadSource {
    pub start: u64,
    pub file: crate::services::cluster::stream_relay::SourceFileIdentity,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NativeTerminalKind {
    #[default]
    Completed,
    Aborted,
}

impl NativeTerminalKind {
    pub fn is_completed(&self) -> bool {
        *self == Self::Completed
    }
}

pub fn codex_payload_turn_id(payload: &Value) -> Option<&str> {
    let turn_id = payload.get("turn_id").and_then(Value::as_str)?;
    (!turn_id.trim().is_empty()).then_some(turn_id)
}

pub fn same_codex_turn(started: Option<&str>, ended: Option<&str>) -> bool {
    matches!((started, ended), (Some(started), Some(ended)) if started == ended)
}

#[derive(Debug, Clone)]
pub struct CapturedTuiTerminalSource {
    pub generation_mtime_ns: i64,
    pub source_file_dev: u64,
    pub source_file_ino: u64,
    pub actor: std::sync::Weak<crate::services::provider::CancelToken>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexTurnError {
    pub message: String,
    pub code: String,
}

impl From<CodexTurnError> for StreamMessage {
    fn from(error: CodexTurnError) -> Self {
        Self::Error {
            message: error.message,
            stderr: error.code,
            exit_code: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum StreamMessage {
    ProviderProcessResumed {
        session_id: String,
    },
    Init {
        session_id: String,
        raw_session_id: Option<String>,
    },
    Text {
        content: String,
    },
    ToolUse {
        name: String,
        input: String,
        tool_use_id: Option<String>,
    },
    ToolResult {
        content: String,
        is_error: bool,
        tool_use_id: Option<String>,
    },
    Thinking {
        summary: Option<String>,
    },
    TaskNotification {
        task_id: String,
        tool_use_id: Option<String>,
        status: String,
        summary: String,
        kind: TaskNotificationKind,
    },
    Done {
        result: String,
        session_id: Option<String>,
    },
    CodexTuiTerminalDone {
        error: Option<CodexTurnError>,
        result: String,
        session_id: Option<String>,
        rollout_path: String,
        tmux_session_name: String,
        turn_nonce: String,
        source_start: u64,
        complete_record_end: u64,
        captured_source: Option<CapturedTuiTerminalSource>,
        kind: NativeTerminalKind,
    },
    ClaudeTuiTerminalDone {
        result: String,
        session_id: Option<String>,
        transcript_path: String,
        tmux_session_name: String,
        turn_nonce: String,
        source_start: u64,
        complete_record_end: u64,
        generation_mtime_ns: i64,
        source_file_dev: u64,
        source_file_ino: u64,
        actor: std::sync::Weak<crate::services::provider::CancelToken>,
        kind: NativeTerminalKind,
    },
    Error {
        message: String,
        stderr: String,
        #[allow(dead_code)]
        exit_code: Option<i32>,
    },
    StatusUpdate {
        model: Option<String>,
        cost_usd: Option<f64>,
        total_cost_usd: Option<f64>,
        #[allow(dead_code)]
        duration_ms: Option<u64>,
        #[allow(dead_code)]
        num_turns: Option<u32>,
        input_tokens: Option<u64>,
        cache_create_tokens: Option<u64>,
        cache_read_tokens: Option<u64>,
        output_tokens: Option<u64>,
    },
    RuntimeReady {
        handoff: RuntimeHandoff,
    },
    OutputOffset {
        offset: u64,
    },
}

impl StreamMessage {
    pub fn redacted_thinking() -> Self {
        Self::Thinking { summary: None }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct SubagentSummary {
    pub tool_count: Option<u64>,
    pub tokens: Option<u64>,
    pub duration_secs: Option<u64>,
}

impl SubagentSummary {
    pub fn is_empty(&self) -> bool {
        self.tool_count.is_none() && self.tokens.is_none() && self.duration_secs.is_none()
    }
}

pub(crate) fn session_id_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:-]*$").expect("Invalid session ID regex pattern")
    })
}

pub fn is_valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty() && session_id.len() <= 64 && session_id_regex().is_match(session_id)
}
