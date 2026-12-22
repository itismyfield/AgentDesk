use super::{CancelToken, ProviderTurnInterruptOutcome, TmuxCleanupPolicy};
use crate::services::provider::cancel_token_cleanup::executor::ExpectedBinding;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRefusal {
    Marker,
    NotApproved,
}

#[derive(Clone)]
pub enum StopTarget {
    Process,
    Refused { name: String, refusal: StopRefusal },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum StopSettlement {
    Legacy,
    Refused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopOutcome {
    pub termination_recorded: bool,
    pub(in crate::services::discord) settlement: StopSettlement,
}

impl StopOutcome {
    pub fn may_clear_inflight(&self) -> bool {
        matches!(self.settlement, StopSettlement::Legacy)
    }
}

impl StopTarget {
    pub fn for_token(token: &CancelToken) -> Self {
        Self::judge(token.tmux_session_name(), None)
    }

    pub(super) fn judge(name: Option<String>, approved: Option<Option<&str>>) -> Self {
        let Some(name) = name else {
            return Self::Process;
        };
        let refusal = match approved {
            Some(approved) if Some(name.as_str()) != approved => StopRefusal::NotApproved,
            _ => StopRefusal::Marker,
        };
        Self::Refused { name, refusal }
    }

    pub fn reaches_legacy_host(&self) -> bool {
        matches!(self, Self::Process)
    }

    pub(super) fn expected_binding(&self) -> ExpectedBinding<'_> {
        match self {
            Self::Process => ExpectedBinding::Decided(None),
            Self::Refused { name, .. } => ExpectedBinding::Decided(Some(name)),
        }
    }

    pub(super) fn settlement(&self, host_refused: bool) -> StopSettlement {
        match self {
            Self::Process if !host_refused => StopSettlement::Legacy,
            _ => StopSettlement::Refused,
        }
    }

    pub(in crate::services::discord) fn effective_policy(
        &self,
        policy: TmuxCleanupPolicy,
    ) -> TmuxCleanupPolicy {
        match policy {
            TmuxCleanupPolicy::CleanupSession { .. } if !self.reaches_legacy_host() => {
                TmuxCleanupPolicy::PreserveSession
            }
            policy => policy,
        }
    }
}

pub(super) fn not_sent() -> ProviderTurnInterruptOutcome {
    ProviderTurnInterruptOutcome {
        tmux_session: None,
        sent_keys: false,
        fallback_sigint_pid: None,
        missing_tmux_session: false,
        sigint_target_missing: false,
    }
}

#[cfg(any(test, feature = "test-support"))]
#[path = "stop_host_fixture_test_support.rs"]
pub mod tests;
