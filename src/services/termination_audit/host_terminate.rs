//! Host-boundary termination warrants. Operator close authority stays distinct from turn stop.

mod contract;

pub use contract::CloseAuthority;
#[cfg(unix)]
pub(crate) use contract::HerdrTermination;
#[cfg(unix)]
pub use contract::RetireFailure;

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
            Self::Replacement(proof) => proof.pane() == Some(target) && self.enabled(),
            #[cfg(unix)]
            Self::Expired(proof) => &proof.target == target && self.enabled(),
            _ => self.enabled(),
        }
    }

    /// Whether `record` is this runtime's own Bound TUI execution, as its source and launch
    /// evidence name it; only such a one may be closed for its age.
    #[cfg(unix)]
    pub fn owns_expired(
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> bool {
        use crate::db::dispatched_sessions::hosted_execution::HostedState;

        let owner = &record.owner;
        let source = &record.source_ref;
        record.state == HostedState::Bound
            && record.external().is_none()
            && crate::services::turn_host::owns_recorded_runtime(owner)
            && matches!(owner.provider.as_str(), "claude" | "codex")
            && source.runtime_root == owner.runtime_root
            && source.channel == owner.channel_id
            && source.logical_key == owner.logical_key
            && source.provider == owner.provider
            && source.execution_nonce == record.execution_nonce
            && record.expected.as_ref().is_some_and(|expected| {
                expected.binding_provider == owner.provider
                    && expected.binding_nonce == record.execution_nonce
            })
    }

    /// Whether an expiry may close sessions now: no operator turned terminations off and nothing
    /// holds this node's input.
    #[cfg(unix)]
    pub fn expiry_enabled() -> bool {
        let config = crate::config_live_reload::current();
        expiry_switch_permits(config.and_then(|config| config.runtime.herdr_terminate_enabled))
            && crate::services::herdr_admission::check().is_ok()
    }

    #[cfg(unix)]
    pub fn for_expired_bound(
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> Option<(Self, crate::services::session_host::HerdrTarget)> {
        if !Self::owns_expired(record) {
            return None;
        }
        let target = crate::services::session_host::herdr_endpoints().target(record)?;
        let proof = herdr_terminate::ExpiredBound {
            codex: record.owner.provider == "codex",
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
                    && (proof.pane().is_none()
                        || crate::services::turn_host::herdr_turn_switched_on_for(
                            &ProviderKind::Codex,
                        ))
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
                Self::expiry_enabled()
                    && crate::services::turn_host::herdr_turn_switched_on_for(&provider)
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
    use super::{CloseAuthority, HerdrTermination};
    use crate::services::session_host::herdr_gate::placed_pending::{
        PlacedPendingClose, PlacedPendingRecovery,
    };
    use crate::services::session_host::termination::terminate_herdr;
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
        terminate_herdr(HerdrTermination::Checked(
            warrant.into_proof(),
            CloseAuthority::Operator,
        ))
    }

    pub(crate) fn terminate_placed_recovery_once(
        recovery: PlacedPendingRecovery,
        fence: &TerminationFence,
    ) -> HerdrTerminateResult {
        terminate_herdr(HerdrTermination::PlacedRecovery(PlacedRecoveryWarrant {
            proof: Box::new(recovery),
            fence,
        }))
    }

    pub fn terminate_fenced(
        target: HerdrTarget,
        fence: &TerminationFence,
        authority: CloseAuthority,
    ) -> HerdrTerminateResult {
        let target = match &authority {
            CloseAuthority::Operator => target,
            CloseAuthority::Replacement(proof) if proof.pane() == Some(&target) => target,
            CloseAuthority::Expired(proof) if proof.target == target => target,
            _ => {
                return HerdrTerminateResult::Refused(TerminateRefusal::Gate(
                    crate::services::session_host::HerdrGateRefusal::OtherNonce,
                ));
            }
        };
        terminate_herdr(HerdrTermination::Checked(
            HerdrCloseProof::Recorded(target, Some(fence)),
            authority,
        ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn verified_expiry_close_respects_an_explicit_termination_veto() {
        assert!(expiry_switch_permits(None));
        assert!(expiry_switch_permits(Some(true)));
        assert!(!expiry_switch_permits(Some(false)));
    }
}
