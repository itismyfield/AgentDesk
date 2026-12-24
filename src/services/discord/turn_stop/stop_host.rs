use super::{CancelToken, ProviderKind, TmuxCleanupPolicy};
use crate::services::provider::cancel_token_cleanup::executor::ExpectedBinding;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRefusal {
    Marker,
    NotApproved,
}

#[derive(Clone)]
pub enum StopTarget {
    Process,
    Recorded,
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
    pub fn for_token(provider: &ProviderKind, token: &CancelToken) -> Self {
        Self::judge(provider, token, token.tmux_session_name(), None)
    }

    pub(super) fn judge(
        provider: &ProviderKind,
        token: &CancelToken,
        name: Option<String>,
        approved: Option<Option<&str>>,
    ) -> Self {
        let Some(name) = name else {
            return match (provider, token.child_pid_value()) {
                (ProviderKind::Antigravity, None) => Self::Recorded,
                _ => Self::Process,
            };
        };
        let refusal = match approved {
            Some(approved) if Some(name.as_str()) != approved => StopRefusal::NotApproved,
            _ => StopRefusal::Marker,
        };
        Self::Refused { name, refusal }
    }

    pub fn reaches_legacy_host(&self) -> bool {
        !matches!(self, Self::Refused { .. })
    }

    pub(super) fn expected_binding(&self) -> ExpectedBinding<'_> {
        match self {
            Self::Process | Self::Recorded => ExpectedBinding::Decided(None),
            Self::Refused { name, .. } => ExpectedBinding::Decided(Some(name)),
        }
    }

    pub(super) fn settlement(&self, host_refused: bool) -> StopSettlement {
        match self {
            Self::Process | Self::Recorded if !host_refused => StopSettlement::Legacy,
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

#[cfg(any(test, feature = "test-support"))]
#[path = "stop_host_fixture_test_support.rs"]
pub mod tests;
