//! Policy pinned at a routine start: the wire-only presentation, whose terminal evidence never
//! replaces the raw body, and whether the run is isolated from its channel's shared session.
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::ProviderKind;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct RoutinePresentation {
    policy: Policy,
    terminal: TerminalEvidence,
    #[serde(skip_serializing_if = "Isolation::is_shared")]
    isolation: Isolation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) process_thread: Option<ProcessThread>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ProcessThread {
    pub(super) parent_channel_id: u64,
    pub(super) channel_id: u64,
    pub(super) provider: String,
    pub(super) turn_nonce: String,
}

pub(super) fn process_thread_policy_kind(provider: &str) -> Option<RuntimeHandoffKind> {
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
            && self.process_thread.is_none()
    }

    /// Pins a headless routine run to its own per-run session.
    pub(super) fn isolate_run(mut self) -> Self {
        self.isolation = Isolation::PerRun;
        self
    }

    pub(super) fn isolated_run(&self) -> bool {
        self.isolation == Isolation::PerRun
    }

    /// A per-run result shown on its own thread stays in that conversation; any other stays out.
    pub(super) fn out_of_conversation(&self) -> bool {
        self.isolated_run() && self.process_thread.is_none()
    }

    pub(super) fn at_start(
        provider: &ProviderKind,
        source: Option<&str>,
        routine_process: bool,
    ) -> Self {
        Self {
            policy: if *provider == ProviderKind::Claude
                && source == Some("routine")
                && routine_process
            {
                Policy::ClaudeProcessC1
            } else {
                Policy::Legacy
            },
            ..Self::default()
        }
    }

    pub(super) fn holds_body(&self) -> bool {
        self.policy == Policy::ClaudeProcessC1
    }

    pub(super) fn observe_terminal(&mut self, result: &str) {
        if !self.holds_body() {
            return;
        }
        self.terminal = match self.terminal {
            TerminalEvidence::Missing if result.trim().is_empty() => TerminalEvidence::Ambiguous,
            TerminalEvidence::Missing if result.trim().eq_ignore_ascii_case("NO_REPLY") => {
                TerminalEvidence::NoReply
            }
            TerminalEvidence::Missing => TerminalEvidence::Full,
            _ => TerminalEvidence::Ambiguous,
        };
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
