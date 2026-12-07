//! Typed verdict a consumer takes before its first state change on a session. Unknown,
//! Conflict, a failed probe or Herdr never admit an automatic clear, finalize or kill.
#![cfg_attr(not(test), allow(dead_code))]

use super::model::{HostKind, HostLiveness, HostSessionRef};
use super::resolve::{ResolvedSessionTarget, TargetHost};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomaticEffect {
    Clear,
    Finalize,
    FailDispatch,
    Recreate,
    Kill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChange {
    /// Turn completion backed by a delivered transcript; host evidence never blocks it.
    TranscriptCompletion,
    /// Repair inferred from the host, with the probe result if one ran.
    Automatic {
        effect: AutomaticEffect,
        observed: Option<HostLiveness>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardRefusal {
    UnknownHost,
    HostConflict,
    ProbeFailed,
}

#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardVerdict {
    /// The consumer's existing legacy decision may run.
    Proceed,
    /// A Herdr session: no automatic state change; its existing recovery owns it.
    DeferredToExistingRecovery,
    Refused(GuardRefusal),
}

pub fn guard_first_state_change(
    target: &ResolvedSessionTarget,
    change: StateChange,
) -> GuardVerdict {
    let StateChange::Automatic { observed, .. } = change else {
        return GuardVerdict::Proceed;
    };
    match &target.host {
        TargetHost::Unknown(_) => GuardVerdict::Refused(GuardRefusal::UnknownHost),
        TargetHost::Conflict { .. } => GuardVerdict::Refused(GuardRefusal::HostConflict),
        TargetHost::Known {
            kind: HostKind::Herdr,
            ..
        } => GuardVerdict::DeferredToExistingRecovery,
        TargetHost::Known { .. } if observed == Some(HostLiveness::ProbeError) => {
            GuardVerdict::Refused(GuardRefusal::ProbeFailed)
        }
        TargetHost::Known { .. } => GuardVerdict::Proceed,
    }
}

/// A tmux/process session the guard admitted for an automatic change. Only
/// [`clear_legacy_session`] builds one, so a keyed entry cannot run unguarded.
#[derive(Debug, PartialEq, Eq)]
pub struct ClearedHostSession {
    name: String,
}

impl ClearedHostSession {
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// The keyed gate's verdict for a caller outside the discord module.
pub enum ChannelTeardown {
    /// A found legacy row with no host trace.
    Cleared(ClearedHostSession),
    /// No sessions row and no marker or inflight trace of another host.
    RowMissing,
    /// Herdr, unknown, conflicting or unreadable evidence, or no runtime to key it.
    Kept,
}

/// The guard verdict for `change`; `Proceed` also needs a tmux/process ref to act on.
pub fn clear_legacy_session(
    target: &ResolvedSessionTarget,
    change: StateChange,
) -> Result<ClearedHostSession, GuardVerdict> {
    match (
        guard_first_state_change(target, change),
        target.legacy_ref(),
    ) {
        (GuardVerdict::Proceed, Some(session)) => Ok(ClearedHostSession {
            name: session.name.to_string(),
        }),
        (GuardVerdict::Proceed, None) => Err(GuardVerdict::Refused(GuardRefusal::UnknownHost)),
        (verdict, _) => Err(verdict),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferReason {
    Herdr,
    UnknownHost,
    HostConflict,
}

/// Answer of the tmux-compatible liveness probe policies read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyProbe {
    Probed(HostLiveness),
    /// No probe ran and the whole row is left alone, inflight or not.
    DeferredToExistingRecovery(DeferReason),
}

impl PolicyProbe {
    /// The `hasLivePane` string; a deferred row reads `unknown`, never `dead`.
    pub fn js_state(self) -> &'static str {
        match self {
            Self::Probed(HostLiveness::Live) => "live",
            Self::Probed(HostLiveness::DeadOrAbsent) => "dead",
            Self::Probed(HostLiveness::ProbeError) | Self::DeferredToExistingRecovery(_) => {
                "unknown"
            }
        }
    }
}

/// Runs `probe` only on a known tmux/process target.
pub fn probe_for_policy(
    target: &ResolvedSessionTarget,
    probe: impl FnOnce(HostSessionRef<'_>) -> HostLiveness,
) -> PolicyProbe {
    if let Some(session) = target.legacy_ref() {
        return PolicyProbe::Probed(probe(session));
    }
    PolicyProbe::DeferredToExistingRecovery(match &target.host {
        TargetHost::Conflict { .. } => DeferReason::HostConflict,
        TargetHost::Known {
            kind: HostKind::Herdr,
            ..
        } => DeferReason::Herdr,
        _ => DeferReason::UnknownHost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::session_host::resolve::{SessionTargetInput, TargetSource, UnknownHost};

    fn target(host: TargetHost) -> ResolvedSessionTarget {
        ResolvedSessionTarget {
            input: SessionTargetInput::SessionKey("claude/h/mac-mini:AgentDesk-claude-x".into()),
            session_key: None,
            host,
        }
    }

    fn known(kind: HostKind, name: &str) -> TargetHost {
        TargetHost::Known {
            kind,
            source: TargetSource::SessionRecord,
            name: name.to_string(),
        }
    }

    fn unknown() -> TargetHost {
        TargetHost::Unknown(UnknownHost::NoHostEvidence)
    }

    fn conflict() -> TargetHost {
        TargetHost::Conflict {
            first: (HostKind::Herdr, TargetSource::SessionRecord),
            second: (HostKind::Tmux, TargetSource::InflightLocator),
        }
    }

    #[test]
    fn transcript_completion_is_never_blocked_by_host_evidence() {
        for host in [
            known(HostKind::Tmux, "t"),
            known(HostKind::from_persisted("process").unwrap(), "p"),
            known(HostKind::Herdr, "w1-1"),
            unknown(),
            conflict(),
        ] {
            assert_eq!(
                guard_first_state_change(&target(host.clone()), StateChange::TranscriptCompletion),
                GuardVerdict::Proceed,
                "{host:?}"
            );
        }
    }
}
