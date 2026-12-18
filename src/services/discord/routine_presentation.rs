//! Policy pinned at a routine start: the wire-only presentation, whose terminal evidence never
//! replaces the raw body, and whether the run is isolated from its channel's shared session.
use crate::services::agent_protocol::RuntimeHandoffKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutinePresentation {
    policy: Policy,
    terminal: TerminalEvidence,
    #[serde(skip_serializing_if = "Isolation::is_shared")]
    isolation: Isolation,
    /// A routine's own turn on any provider; stored only when set so other rows keep their bytes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    routine: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    scheduled_start: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_thread: Option<ProcessThread>,
    #[serde(skip_serializing_if = "Option::is_none")]
    final_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessThread {
    pub parent_channel_id: u64,
    pub channel_id: u64,
    pub provider: String,
    pub turn_nonce: String,
}

pub fn process_thread_policy_kind(provider: &str) -> Option<RuntimeHandoffKind> {
    match provider {
        "claude" => Some(RuntimeHandoffKind::ClaudeTui),
        "codex" => Some(RuntimeHandoffKind::CodexTui),
        _ => None,
    }
}

/// A per-run turn owns no channel state: every completer and recovery reads this pin. `Shared`
/// is not stored, so a shared row keeps its bytes and a row from before the pin reads `Shared`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Isolation {
    #[default]
    Shared,
    PerRun,
}

impl Isolation {
    fn is_shared(&self) -> bool {
        *self == Self::Shared
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Policy {
    #[default]
    Legacy,
    ClaudeProcessC1,
    FinalResult,
    FinalMessage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TerminalEvidence {
    #[default]
    Missing,
    NoReply,
    Full,
    Ambiguous,
}

impl RoutinePresentation {
    pub(super) fn is_legacy_default(&self) -> bool {
        self.policy == Policy::Legacy
            && self.terminal == TerminalEvidence::Missing
            && self.isolation == Isolation::Shared
            && !self.routine
            && !self.scheduled_start
            && self.process_thread.is_none()
            && self.final_message.is_none()
    }

    /// Pins a headless routine run to its own per-run session.
    pub fn isolate_run(mut self) -> Self {
        self.isolation = Isolation::PerRun;
        self
    }

    pub fn isolated_run(&self) -> bool {
        self.isolation == Isolation::PerRun
    }

    /// A per-run result shown on its own thread stays in that conversation; any other stays out.
    pub fn out_of_conversation(&self) -> bool {
        self.isolated_run() && self.process_thread.is_none()
    }

    pub fn holds_body(&self) -> bool {
        self.policy != Policy::Legacy
    }
}
