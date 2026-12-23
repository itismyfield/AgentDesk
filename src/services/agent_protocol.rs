use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::OnceLock;

pub(crate) mod claude_record;
mod handoff_kind;
pub use handoff_kind::RuntimeHandoffKind;

/// Reference list of known Claude Code tools.
///
/// No longer used for CLI gating — the Claude CLI is invoked without `--allowed-tools`
/// so that newly released tools (e.g. `Monitor`) are exposed automatically. This list
/// remains as the baseline for session-level defaults and legacy migration fallbacks.
/// Update when Anthropic ships new tools so user-facing configuration stays accurate.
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
    /// Streaming message types for provider responses consumed by Discord orchestration.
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

/// Where a producer began reading the turn it hands off, in the transcript file it opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnReadSource {
    pub start: u64,
    pub file: crate::services::cluster::stream_relay::SourceFileIdentity,
}

/// How a provider's own terminal record ended its turn; every pre-existing producer is `Completed`.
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

/// The turn a Codex rollout payload names; a missing, null or empty `turn_id` names none.
pub fn codex_payload_turn_id(payload: &Value) -> Option<&str> {
    let turn_id = payload.get("turn_id").and_then(Value::as_str)?;
    (!turn_id.trim().is_empty()).then_some(turn_id)
}

/// Two Codex records belong to one turn only when both name it; unnamed records never match.
pub fn same_codex_turn(started: Option<&str>, ended: Option<&str>) -> bool {
    matches!((started, ended), (Some(started), Some(ended)) if started == ended)
}

/// Source captured by a native reader before an idle bridge claims its actor.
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
            stdout: String::new(),
            stderr: error.code,
            exit_code: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum StreamMessage {
    /// A newly started provider process proved that it resumed this session.
    ProviderProcessResumed {
        session_id: String,
    },
    /// Initialization - contains session_id
    Init {
        session_id: String,
        raw_session_id: Option<String>,
    },
    /// Text response chunk
    Text {
        content: String,
    },
    /// Tool use started.
    ///
    /// `tool_use_id` is the provider-assigned identifier for this tool
    /// invocation (Anthropic `id`, etc.). It lets consumers pair a
    /// `ToolResult` back to the exact `ToolUse` instead of relying on FIFO
    /// ordering, which mis-pairs when a long-running tool (e.g. a Task
    /// subagent) returns after intervening short foreground tools. Backends
    /// that cannot surface an id leave this `None`, in which case consumers
    /// fall back to FIFO pairing.
    ToolUse {
        name: String,
        input: String,
        tool_use_id: Option<String>,
    },
    /// Tool execution result.
    ///
    /// `tool_use_id` mirrors the originating [`StreamMessage::ToolUse`] id so
    /// the result can be matched to its tool use precisely. `None` when the
    /// backend does not provide one.
    ToolResult {
        content: String,
        is_error: bool,
        tool_use_id: Option<String>,
    },
    /// Provider thinking/reasoning progress marker. Raw reasoning payloads must stay redacted.
    Thinking {
        summary: Option<String>,
    },
    /// Background task notification
    TaskNotification {
        task_id: String,
        /// Originating tool-use id when the provider/harness surfaces one (for
        /// example Claude Code background Bash `<tool-use-id>` notifications).
        /// `None` means consumers must not guess an owner.
        tool_use_id: Option<String>,
        status: String,
        summary: String,
        kind: TaskNotificationKind,
    },
    /// Completion
    Done {
        result: String,
        session_id: Option<String>,
    },
    /// Codex TUI completion with one cancel-fenced raw rollout witness.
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
    /// Claude terminal read from the captured file descriptor and actor.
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
    /// Error
    Error {
        message: String,
        #[allow(dead_code)]
        stdout: String,
        stderr: String,
        #[allow(dead_code)]
        exit_code: Option<i32>,
    },
    /// Statusline info extracted from result/assistant events.
    ///
    /// Token fields are snapshots of the latest provider usage known for the
    /// turn. For context-window occupancy, consumers must count cache-create
    /// and cache-read input tokens with raw input tokens, and must not add
    /// output tokens.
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
    /// Latest read offset in a growing tmux output file
    OutputOffset {
        offset: u64,
    },
}

impl StreamMessage {
    pub fn redacted_thinking() -> Self {
        Self::Thinking { summary: None }
    }
}

/// Final accounting for a finished subagent, mirroring the Claude TUI's
/// `Done (N tool uses · M tokens · Xs)` summary. Reconstructed from the parent
/// transcript's Task `toolUseResult` (`totalToolUseCount` / `totalTokens` /
/// `totalDurationMs`) and/or the per-subagent `subagents/agent-<id>.jsonl`
/// rollout (#3086). Each field is optional so a partial/older transcript that
/// surfaces only some of the values still renders what it can.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct SubagentSummary {
    /// Number of tool invocations the subagent issued (`totalToolUseCount`).
    pub tool_count: Option<u64>,
    /// Total tokens attributed to the subagent (`totalTokens`).
    pub tokens: Option<u64>,
    /// Wall-clock duration in seconds (`totalDurationMs` / 1000).
    pub duration_secs: Option<u64>,
}

impl SubagentSummary {
    /// `true` when no field carries a value, so callers can skip emitting an
    /// empty `Done (...)` summary line.
    pub fn is_empty(&self) -> bool {
        self.tool_count.is_none() && self.tokens.is_none() && self.duration_secs.is_none()
    }
}

/// Cached regex pattern for session ID validation.
pub(crate) fn session_id_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:-]*$").expect("Invalid session ID regex pattern")
    })
}

/// Validate session ID format for provider resume flags.
///
/// Leading dashes are rejected so a session id can never be interpreted as a
/// provider CLI flag when appended after `--resume`/`--resume-session-id`.
/// Max length reduced to 64 characters for security.
pub fn is_valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty() && session_id.len() <= 64 && session_id_regex().is_match(session_id)
}
