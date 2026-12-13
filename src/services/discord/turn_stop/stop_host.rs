use super::{Arc, CancelToken, ProviderKind, ProviderTurnInterruptOutcome, TmuxCleanupPolicy};
use crate::services::provider::cancel_token_cleanup::executor::ExpectedBinding;
#[cfg(any(test, feature = "test-support"))]
use crate::services::{
    claude_tui::host_input::MutationGate,
    session_host::{HostKind, InteractiveSessionHost, ResolvedSessionTarget, TargetHost},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyTmuxName {
    name: String,
    approved: bool,
}

impl LegacyTmuxName {
    pub(super) fn as_str(&self) -> &str {
        &self.name
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopRefusal {
    Marker,
    NotApproved,
    #[cfg(any(test, feature = "test-support"))]
    Unknown,
    #[cfg(any(test, feature = "test-support"))]
    Conflict,
    #[cfg(any(test, feature = "test-support"))]
    Unsupported {
        kind: HostKind,
        op: &'static str,
    },
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub struct HerdrStopTarget {
    pub(super) session: String,
    pub(super) pane: String,
    pub(super) host: Arc<dyn InteractiveSessionHost>,
    pub(super) gate: Arc<dyn MutationGate + Send + Sync>,
}

#[derive(Clone)]
pub enum StopTarget {
    Process,
    LegacyTmux(LegacyTmuxName),
    #[cfg(any(test, feature = "test-support"))]
    Herdr(HerdrStopTarget),
    Refused {
        name: String,
        refusal: StopRefusal,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum StopSettlement {
    Legacy,
    Refused,
    #[cfg(any(test, feature = "test-support"))]
    HostOwned,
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

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HerdrStopWrite {
    Confirmed,
    Indeterminate(String),
}

impl StopTarget {
    pub fn for_token(token: &CancelToken) -> Self {
        Self::judge(token.tmux_session_name(), None)
    }

    pub(super) fn for_session(name: &str) -> Self {
        Self::judge(Some(name.to_string()), None)
    }

    pub(super) fn judge(name: Option<String>, approved: Option<Option<&str>>) -> Self {
        let Some(name) = name else {
            return Self::Process;
        };
        let legacy = |approved| {
            Self::LegacyTmux(LegacyTmuxName {
                name: name.clone(),
                approved,
            })
        };
        let refusal = match approved {
            Some(approved) if Some(name.as_str()) == approved => return legacy(true),
            Some(_) => StopRefusal::NotApproved,
            None if crate::services::discord::host_liveness::local_tmux(&name, None) => {
                return legacy(false);
            }
            None => StopRefusal::Marker,
        };
        Self::Refused { name, refusal }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn from_session_target(
        provider: &ProviderKind,
        session: &str,
        target: &ResolvedSessionTarget,
        host: Arc<dyn InteractiveSessionHost>,
        gate: Arc<dyn MutationGate + Send + Sync>,
    ) -> Self {
        let refused = |refusal| Self::Refused {
            name: session.to_string(),
            refusal,
        };
        match &target.host {
            TargetHost::Known {
                kind: HostKind::Herdr,
                name,
                ..
            } if matches!(provider, ProviderKind::Claude) => Self::Herdr(HerdrStopTarget {
                session: session.to_string(),
                pane: name.clone(),
                host,
                gate,
            }),
            TargetHost::Known { kind, .. } => refused(StopRefusal::Unsupported {
                kind: *kind,
                op: "interrupt_until_p10",
            }),
            TargetHost::Unknown(_) => refused(StopRefusal::Unknown),
            TargetHost::Conflict { .. } => refused(StopRefusal::Conflict),
        }
    }

    pub(super) fn legacy_name(&self) -> Option<&LegacyTmuxName> {
        match self {
            Self::LegacyTmux(name) => Some(name),
            _ => None,
        }
    }

    pub fn reaches_legacy_host(&self) -> bool {
        matches!(self, Self::Process | Self::LegacyTmux(_))
    }

    pub(super) fn expected_binding(&self) -> ExpectedBinding<'_> {
        match self {
            Self::Process => ExpectedBinding::Decided(None),
            Self::LegacyTmux(name) if name.approved => ExpectedBinding::Approved(Some(&name.name)),
            Self::LegacyTmux(name) => ExpectedBinding::Decided(Some(&name.name)),
            #[cfg(any(test, feature = "test-support"))]
            Self::Herdr(target) => ExpectedBinding::Decided(Some(&target.session)),
            Self::Refused { name, .. } => ExpectedBinding::Decided(Some(name)),
        }
    }

    pub(super) fn settlement(&self, host_refused: bool) -> StopSettlement {
        match self {
            Self::Process | Self::LegacyTmux(_) if !host_refused => StopSettlement::Legacy,
            #[cfg(any(test, feature = "test-support"))]
            Self::Herdr(_) => StopSettlement::HostOwned,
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

pub async fn interrupt_unhosted(
    target: &StopTarget,
    provider: &ProviderKind,
    token: &Arc<CancelToken>,
    reason: &str,
) -> ProviderTurnInterruptOutcome {
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = token;
    match target {
        #[cfg(any(test, feature = "test-support"))]
        StopTarget::Herdr(herdr) if matches!(provider, ProviderKind::Claude) => {
            super::claude_stop_delivery::herdr::interrupt_claude_turn_on_herdr(token, herdr, reason)
                .await
        }
        StopTarget::Refused { name, refusal } => {
            let provider = provider.as_str();
            let message = "stop interrupt refused: host is not a confirmed legacy tmux";
            tracing::warn!(%name, ?refusal, provider, reason, "{message}");
            not_sent()
        }
        _ => {
            tracing::warn!(
                provider = provider.as_str(),
                reason,
                "stop interrupt unsupported on this host"
            );
            not_sent()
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
