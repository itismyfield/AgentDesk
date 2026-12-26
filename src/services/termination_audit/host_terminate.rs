mod contract;

pub use contract::CloseAuthority;
#[cfg(unix)]
pub(crate) use contract::HerdrTermination;
#[cfg(unix)]
pub use contract::RetireFailure;

#[cfg(unix)]
pub struct ExpiredBound(());

impl CloseAuthority {
    #[cfg(all(unix, any(test, feature = "test-support")))]
    pub fn expiry_switch_permits_for_test(operator_switch: Option<bool>) -> bool {
        expiry_switch_permits(operator_switch)
    }

    pub(crate) fn permits(&self, _: &crate::services::session_host::HerdrTarget) -> bool {
        matches!(self, Self::Operator) && self.enabled()
    }

    #[cfg(unix)]
    fn owns_expired(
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

    #[cfg(unix)]
    fn expiry_enabled() -> bool {
        let config = crate::config_live_reload::current();
        expiry_switch_permits(config.and_then(|config| config.runtime.session_terminate_enabled))
            && crate::services::herdr_admission::check().is_ok()
    }

    #[cfg(unix)]
    pub fn for_expired_bound(
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> Option<(
        Self,
        Box<crate::services::session_host::registry::CoreExecution>,
    )> {
        use crate::services::session_host::registry::execution_host;
        if !Self::owns_expired(record) {
            return None;
        }
        let target = execution_host(record)?;
        Some((Self::Expired(ExpiredBound(())), target))
    }

    pub fn enabled(&self) -> bool {
        match self {
            Self::Operator => crate::services::session_host::operation_policy::terminate_enabled(),
            #[cfg(unix)]
            Self::Replacement(proof) => {
                !proof.cancelled() && crate::services::herdr_admission::check().is_ok()
            }
            #[cfg(unix)]
            Self::Expired(_) => Self::expiry_enabled(),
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

    pub(crate) use contract::{HerdrCloseProof, PlacedRecoveryWarrant};
    pub use contract::{HerdrTerminateResult, OperatorTerminateWarrant, TerminateRefusal};

    impl<'a> OperatorTerminateWarrant<'a> {
        #[cfg(any(test, feature = "test-support"))]
        pub fn issue(target: HerdrTarget) -> Self {
            Self {
                proof: HerdrCloseProof::Recorded(target, None),
            }
        }
        pub fn issue_placed(placed: PlacedPendingClose, fence: &'a TerminationFence) -> Self {
            Self {
                proof: HerdrCloseProof::Placed(Box::new(placed), fence),
            }
        }
    }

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
