//! Host-boundary termination warrants. Operator close authority stays distinct from turn stop.

use std::borrow::Cow;

use crate::services::session_host::{HostedRuntimeLocator, InteractiveSessionHost};

mod contract;

#[cfg(unix)]
pub(crate) use contract::HerdrTermination;
#[cfg(unix)]
pub use contract::RetireFailure;
use contract::TerminateProof;
pub use contract::{CloseAuthority, HostTerminateEffect, HostTerminateWarrant, TERMINATE_OP};

/// The execution-identity owner's comparison for the target, as it returned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityVerdict {
    Match,
    Mismatch,
    Unknown,
}

/// The delivery/cancel owner's answer for the target's current turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopVerdict {
    DeliveryFencePermits,
    CancelCommitted,
    Withheld,
}

impl HostTerminateWarrant<'_> {
    /// Only an identity `Match` with a permitting stop verdict yields a warrant.
    pub(super) fn issue(
        target: HostedRuntimeLocator,
        identity: IdentityVerdict,
        stop: StopVerdict,
    ) -> Option<Self> {
        let cleared = identity == IdentityVerdict::Match
            && matches!(
                stop,
                StopVerdict::DeliveryFencePermits | StopVerdict::CancelCommitted
            );
        cleared.then_some(Self {
            proof: TerminateProof::Identity(Cow::Owned(target)),
        })
    }
}

pub fn terminate_hosted_session(
    host: &dyn InteractiveSessionHost,
    warrant: HostTerminateWarrant<'_>,
) -> HostTerminateEffect {
    host.terminate(warrant)
}

impl CloseAuthority {
    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn expiry_switch_permits_for_test(operator_switch: Option<bool>) -> bool {
        expiry_switch_permits(operator_switch)
    }

    pub(crate) fn permits(&self, target: &crate::services::session_host::HerdrTarget) -> bool {
        #[cfg(not(unix))]
        let _ = target;
        match self {
            #[cfg(unix)]
            Self::Replacement(proof) => proof.target() == target && self.enabled(),
            #[cfg(unix)]
            Self::Expired(proof) => &proof.target == target && self.enabled(),
            _ => self.enabled(),
        }
    }

    #[cfg(unix)]
    pub fn for_expired_bound(
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> Option<(Self, crate::services::session_host::HerdrTarget)> {
        use crate::db::dispatched_sessions::hosted_execution::HostedState;

        let owner = &record.owner;
        let source = &record.source_ref;
        let expected = record.expected.as_ref()?;
        if record.state != HostedState::Bound
            || record.external().is_some()
            || !crate::services::turn_host::owns_recorded_runtime(owner)
            || source.runtime_root != owner.runtime_root
            || source.channel != owner.channel_id
            || source.logical_key != owner.logical_key
            || source.provider != owner.provider
            || source.execution_nonce != record.execution_nonce
            || expected.binding_provider != owner.provider
            || expected.binding_nonce != record.execution_nonce
        {
            return None;
        }
        let codex = match owner.provider.as_str() {
            "claude" => false,
            "codex" => true,
            _ => return None,
        };
        let target = crate::services::session_host::herdr_endpoints().target(record)?;
        let proof = herdr_terminate::ExpiredBound {
            codex,
            target: target.clone(),
        };
        Some((Self::Expired(proof), target))
    }

    pub fn enabled(&self) -> bool {
        match self {
            Self::Operator => crate::services::session_host::operation_policy::terminate_enabled(),
            #[cfg(unix)]
            Self::Replacement(proof) => {
                use crate::services::provider::ProviderKind;
                !proof.cancelled()
                    && crate::services::turn_host::herdr_turn_switched_on_for(&ProviderKind::Codex)
                    && crate::services::herdr_admission::check().is_ok()
            }
            #[cfg(unix)]
            Self::Expired(proof) => {
                use crate::services::provider::ProviderKind;
                let provider = if proof.codex {
                    ProviderKind::Codex
                } else {
                    ProviderKind::Claude
                };
                expiry_switch_permits(
                    crate::config_live_reload::current()
                        .and_then(|config| config.runtime.herdr_terminate_enabled),
                ) && crate::services::turn_host::herdr_turn_switched_on_for(&provider)
                    && crate::services::herdr_admission::check().is_ok()
            }
        }
    }
}

#[cfg(unix)]
fn expiry_switch_permits(operator_switch: Option<bool>) -> bool {
    operator_switch != Some(false)
}

#[cfg(unix)]
pub mod herdr_terminate {
    use super::{CloseAuthority, HerdrTermination, HostTerminateWarrant, TerminateProof};
    use crate::services::session_host::herdr_gate::placed_pending::{
        PlacedPendingClose, PlacedPendingRecovery,
    };
    use crate::services::session_host::{HerdrTarget, TerminationFence};

    mod contract;

    pub(super) use contract::ExpiredBound;
    pub(crate) use contract::{HerdrCloseProof, PlacedRecoveryWarrant};
    pub use contract::{HerdrTerminateResult, OperatorTerminateWarrant, TerminateRefusal};

    impl<'a> OperatorTerminateWarrant<'a> {
        #[cfg(any(test, feature = "test-support"))]
        pub fn issue(target: HerdrTarget) -> Self {
            Self {
                proof: HerdrCloseProof::Recorded(target, None),
            }
        }
        pub fn issue_fenced(target: HerdrTarget, fence: &'a TerminationFence) -> Self {
            Self {
                proof: HerdrCloseProof::Recorded(target, Some(fence)),
            }
        }

        pub fn issue_placed(placed: PlacedPendingClose, fence: &'a TerminationFence) -> Self {
            Self {
                proof: HerdrCloseProof::Placed(Box::new(placed), fence),
            }
        }
    }

    /// Consumes the operator proof; no locator or cancel verdict can replace it.
    pub fn terminate_herdr_once(warrant: OperatorTerminateWarrant<'_>) -> HerdrTerminateResult {
        terminate(HostTerminateWarrant::from_operator(warrant))
    }

    pub(crate) fn terminate_placed_recovery_once(
        recovery: PlacedPendingRecovery,
        fence: &TerminationFence,
    ) -> HerdrTerminateResult {
        terminate(HostTerminateWarrant {
            proof: TerminateProof::Herdr(HerdrTermination::PlacedRecovery(PlacedRecoveryWarrant {
                proof: Box::new(recovery),
                fence,
            })),
        })
    }

    pub fn terminate_fenced(
        target: HerdrTarget,
        fence: &TerminationFence,
        authority: CloseAuthority,
    ) -> HerdrTerminateResult {
        match authority {
            CloseAuthority::Operator => {
                terminate_herdr_once(OperatorTerminateWarrant::issue_fenced(target, fence))
            }
            CloseAuthority::Replacement(proof) => terminate(HostTerminateWarrant {
                proof: TerminateProof::Herdr(HerdrTermination::Checked(
                    HerdrCloseProof::Recorded(proof.target().clone(), Some(fence)),
                    CloseAuthority::Replacement(proof),
                )),
            }),
            CloseAuthority::Expired(proof) => {
                if proof.target != target {
                    return HerdrTerminateResult::Refused(TerminateRefusal::Gate(
                        crate::services::session_host::HerdrGateRefusal::OtherNonce,
                    ));
                }
                terminate(HostTerminateWarrant {
                    proof: TerminateProof::Herdr(HerdrTermination::Checked(
                        HerdrCloseProof::Recorded(target, Some(fence)),
                        CloseAuthority::Expired(proof),
                    )),
                })
            }
        }
    }

    fn terminate(warrant: HostTerminateWarrant<'_>) -> HerdrTerminateResult {
        use super::{HostTerminateEffect, terminate_hosted_session};
        use crate::services::session_host::{HostKind, host_for};

        match terminate_hosted_session(host_for(HostKind::Herdr), warrant) {
            HostTerminateEffect::Close(result) => result,
            HostTerminateEffect::Refused(why) => {
                unreachable!("a Herdr warrant always selects the Herdr adapter: {why:?}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::services::session_host::{
        HostCapabilities, HostError, HostKind, HostLiveness, HostMutation, HostPresence,
        HostRefusal, HostSessionRef, host_for,
    };

    fn target(kind: HostKind) -> HostedRuntimeLocator {
        HostedRuntimeLocator {
            execution_node: None,
            host_kind: kind,
            host_session_id: "AgentDesk-claude-p3".to_string(),
            pane: Some("pane-1".to_string()),
        }
    }

    fn warrant(kind: HostKind) -> HostTerminateWarrant<'static> {
        HostTerminateWarrant::issue(
            target(kind),
            IdentityVerdict::Match,
            StopVerdict::CancelCommitted,
        )
        .expect("match with a committed cancel issues a warrant")
    }

    /// Counts every host call except `kind`, so a refusal that reaches for
    /// input, interrupt or capture shows up.
    struct SpyHost {
        kind: HostKind,
        calls: AtomicUsize,
    }

    impl SpyHost {
        fn touch(&self) {
            self.calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl InteractiveSessionHost for SpyHost {
        fn kind(&self) -> HostKind {
            self.kind
        }
        fn capabilities(&self) -> HostCapabilities {
            self.touch();
            HostCapabilities::default()
        }
        fn presence(&self, _: HostSessionRef<'_>) -> HostPresence {
            self.touch();
            HostPresence::Present
        }
        fn liveness(&self, _: HostSessionRef<'_>) -> HostLiveness {
            self.touch();
            HostLiveness::Live
        }
        fn send_text(&self, _: HostSessionRef<'_>, _: &str) -> Result<HostMutation, HostError> {
            self.touch();
            Ok(HostMutation::Confirmed)
        }
        fn send_keys(&self, _: HostSessionRef<'_>, _: &[&str]) -> Result<HostMutation, HostError> {
            self.touch();
            Ok(HostMutation::Confirmed)
        }
        fn interrupt(&self, _: HostSessionRef<'_>) -> Result<HostMutation, HostError> {
            self.touch();
            Ok(HostMutation::Confirmed)
        }
        fn capture_screen(&self, _: HostSessionRef<'_>, _: i32) -> Result<String, HostError> {
            self.touch();
            Ok(String::new())
        }
        fn current_working_dir(&self, _: HostSessionRef<'_>) -> Result<Option<PathBuf>, HostError> {
            self.touch();
            Ok(None)
        }
        fn execution_pid(&self, _: HostSessionRef<'_>) -> Result<Option<u32>, HostError> {
            self.touch();
            Ok(None)
        }
    }

    #[cfg(unix)]
    #[test]
    fn verified_expiry_close_respects_an_explicit_termination_veto() {
        assert!(expiry_switch_permits(None));
        assert!(expiry_switch_permits(Some(true)));
        assert!(!expiry_switch_permits(Some(false)));
    }

    fn persisted_warrant(marker: &str) -> Option<HostTerminateWarrant<'static>> {
        HostKind::from_persisted(marker).map(warrant)
    }

    #[test]
    fn persisted_warrant_rejects_unknown_and_cannot_terminate_legacy_host() {
        assert!(persisted_warrant("unregistered-host").is_none());
        assert!(persisted_warrant("tmux").is_none());
        let kind = HostKind::from_persisted("process").expect("legacy marker");
        let spy = SpyHost {
            kind,
            calls: AtomicUsize::new(0),
        };
        let legacy = persisted_warrant("process").expect("legacy warrant");
        assert_eq!(
            terminate_hosted_session(&spy, legacy),
            HostTerminateEffect::Refused(HostRefusal::Unsupported {
                kind,
                op: TERMINATE_OP,
            })
        );
        assert_eq!(spy.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn host_terminate_refuses_every_current_host_without_touching_it() {
        for marker in ["process", "herdr"] {
            let kind = HostKind::from_persisted(marker).expect("recognized host marker");
            let unsupported = HostTerminateEffect::Refused(HostRefusal::Unsupported {
                kind,
                op: TERMINATE_OP,
            });
            assert_eq!(
                terminate_hosted_session(host_for(kind), warrant(kind)),
                unsupported
            );
            let spy = SpyHost {
                kind,
                calls: AtomicUsize::new(0),
            };
            assert_eq!(terminate_hosted_session(&spy, warrant(kind)), unsupported);
            assert_eq!(spy.calls.load(Ordering::SeqCst), 0, "{kind:?}");
        }
    }

    #[test]
    fn host_terminate_refuses_a_warrant_for_another_host_kind() {
        let refusal =
            terminate_hosted_session(host_for(HostKind::Process), warrant(HostKind::Herdr));
        assert!(
            matches!(&refusal, HostTerminateEffect::Refused(HostRefusal::Precondition(why)) if why.contains("herdr")),
            "{refusal:?}"
        );
    }

    #[test]
    fn host_terminate_warrant_needs_identity_match_and_a_permitting_stop() {
        use IdentityVerdict::{Match, Mismatch, Unknown};
        use StopVerdict::{CancelCommitted, DeliveryFencePermits, Withheld};
        let cleared = [(Match, DeliveryFencePermits), (Match, CancelCommitted)];
        for identity in [Match, Mismatch, Unknown] {
            for stop in [DeliveryFencePermits, CancelCommitted, Withheld] {
                let issued =
                    HostTerminateWarrant::issue(target(HostKind::Herdr), identity, stop).is_some();
                assert_eq!(
                    issued,
                    cleared.contains(&(identity, stop)),
                    "{identity:?}/{stop:?}"
                );
            }
        }
    }
}
