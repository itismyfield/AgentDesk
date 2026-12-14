//! Policy pinned at a routine start: the wire-only presentation, whose terminal evidence never
//! replaces the raw body, and whether the run is isolated from its channel's shared session.
use crate::db::session_transcripts::NO_REPLY_RESULT_STATUS;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::ProviderKind;
use crate::utils::format::is_no_reply_only;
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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    result_in_conversation: bool,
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

impl Policy {
    fn final_only(self) -> bool {
        matches!(self, Self::FinalResult | Self::FinalMessage)
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TerminalPresentation {
    Full,
    NoVisibleResult,
}

impl RoutinePresentation {
    pub(super) fn is_legacy_default(&self) -> bool {
        self.policy == Policy::Legacy
            && self.terminal == TerminalEvidence::Missing
            && self.isolation == Isolation::Shared
            && !self.routine
            && !self.scheduled_start
            && self.process_thread.is_none()
            && !self.result_in_conversation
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

    pub fn include_in_conversation(&mut self) {
        self.result_in_conversation = true;
    }

    /// A per-run result shown on its own thread stays in that conversation; any other stays out.
    pub fn out_of_conversation(&self) -> bool {
        self.isolated_run() && self.process_thread.is_none() && !self.result_in_conversation
    }

    pub fn at_start(provider: &ProviderKind, source: Option<&str>, routine_process: bool) -> Self {
        Self {
            policy: if *provider == ProviderKind::Claude
                && source == Some("routine")
                && routine_process
            {
                Policy::ClaudeProcessC1
            } else {
                Policy::Legacy
            },
            terminal: TerminalEvidence::Missing,
            isolation: Isolation::Shared,
            routine: source == Some("routine"),
            ..Self::default()
        }
    }

    pub fn show_final_only(
        mut self,
        provider: &ProviderKind,
        explicit_thread_process: bool,
    ) -> Self {
        if self.routine && explicit_thread_process {
            self.policy = match provider {
                ProviderKind::Claude => Policy::FinalResult,
                _ => Policy::FinalMessage,
            };
        }
        self
    }

    pub fn holds_body(&self) -> bool {
        self.policy != Policy::Legacy
    }

    pub fn observe_message(&mut self, message: &str) {
        if self.policy.final_only() && !message.trim().is_empty() {
            self.final_message = Some(message.trim().to_owned());
        }
    }

    pub fn final_body<'a>(&'a self, body: &'a str) -> &'a str {
        match (&self.final_message, self.terminal) {
            (Some(message), TerminalEvidence::Full) if self.policy.final_only() => message,
            _ => body,
        }
    }

    pub fn result_status(&self) -> &'static str {
        if self.policy.final_only() && self.terminal == TerminalEvidence::NoReply {
            NO_REPLY_RESULT_STATUS
        } else {
            "success"
        }
    }

    pub(super) fn scheduled_start(&self) -> bool {
        self.scheduled_start
    }

    /// Launch metadata locates the claim. The claim must belong to the admitted turn.
    pub async fn pin_scheduled_start(
        &mut self,
        pool: Option<&sqlx::PgPool>,
        metadata: Option<&serde_json::Value>,
        turn_id: &str,
    ) {
        let Some((pool, metadata)) = pool.zip(metadata).filter(|_| self.routine) else {
            return;
        };
        let text = |field: &str| metadata.get(field).and_then(serde_json::Value::as_str);
        let (Some(routine_id), Some(run_id)) = (text("routine_id"), text("routine_run_id")) else {
            return;
        };
        if text("turn_id") != Some(turn_id) {
            return;
        }
        use adk_engine::services::routines::store::RoutineStore;
        match RoutineStore::owns_scheduled_turn(pool, routine_id, run_id, turn_id).await {
            Ok(scheduled) => self.scheduled_start = scheduled,
            Err(error) => {
                tracing::warn!(%run_id, %turn_id, %error, "could not read routine start origin");
            }
        }
    }

    pub fn observe_terminal(&mut self, result: &str) {
        if !self.holds_body() && !self.routine {
            return;
        }
        if self.policy == Policy::FinalResult && !result.trim().is_empty()
            || self.policy == Policy::FinalMessage && self.final_message.is_none()
        {
            self.observe_message(result);
        }
        let result = match self.final_message.as_deref() {
            Some(message) if self.policy.final_only() => message,
            _ => result,
        };
        self.terminal = match self.terminal {
            TerminalEvidence::Missing if result.trim().is_empty() => TerminalEvidence::Ambiguous,
            TerminalEvidence::Missing if is_no_reply_only(result) => TerminalEvidence::NoReply,
            TerminalEvidence::Missing => TerminalEvidence::Full,
            _ => TerminalEvidence::Ambiguous,
        };
    }

    /// Whether the finished turn posts no body. A body that was not held is quiet only when all of
    /// it is the no-reply token, the same judgement its run record makes.
    pub(super) fn quiet(&self, body: &str) -> bool {
        self.terminal_presentation() == TerminalPresentation::NoVisibleResult
            || (self.routine
                && self.terminal == TerminalEvidence::NoReply
                && is_no_reply_only(body))
    }

    pub(super) fn terminal_presentation(&self) -> TerminalPresentation {
        if self.holds_body() {
            match self.terminal {
                TerminalEvidence::NoReply => return TerminalPresentation::NoVisibleResult,
                TerminalEvidence::Missing | TerminalEvidence::Ambiguous => {
                    tracing::warn!(classification = ?self.terminal, "routine terminal classification preserves full body");
                }
                TerminalEvidence::Full => {}
            }
        }
        TerminalPresentation::Full
    }
}

#[cfg(test)]
mod tests;
