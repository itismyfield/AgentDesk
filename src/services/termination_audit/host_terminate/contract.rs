//! Opaque host-close proof and reply data; issuer policy stays with the parent.

use std::borrow::Cow;

#[cfg(unix)]
use super::herdr_terminate::{
    HerdrCloseProof, HerdrTerminateResult, OperatorTerminateWarrant, PlacedRecoveryWarrant,
};
#[cfg(unix)]
use crate::services::codex::herdr_turn::ChangedOptions;
#[cfg(unix)]
use crate::services::session_host::HerdrTarget;
use crate::services::session_host::{HostKind, HostRefusal, HostedRuntimeLocator};

/// Operation name carried by the `Unsupported` refusal.
pub const TERMINATE_OP: &str = "terminate";

/// Proof that the existing owners cleared this exact target. Not a lease or a
/// new authority: it only carries their verdicts and is consumed by one call.
pub struct HostTerminateWarrant<'a> {
    pub(super) proof: TerminateProof<'a>,
}

pub enum CloseAuthority {
    Operator,
    #[cfg(unix)]
    Replacement(ChangedOptions),
    #[cfg(unix)]
    Expired(ExpiredBound),
}

#[cfg(unix)]
pub struct ExpiredBound {
    pub(super) codex: bool,
    pub(super) target: HerdrTarget,
}

#[cfg(unix)]
pub(crate) enum HerdrTermination<'a> {
    Checked(HerdrCloseProof<'a>, CloseAuthority),
    PlacedRecovery(PlacedRecoveryWarrant<'a>),
}

pub(super) enum TerminateProof<'a> {
    Identity(Cow<'a, HostedRuntimeLocator>),
    #[cfg(unix)]
    Herdr(HerdrTermination<'a>),
}

impl HostTerminateWarrant<'_> {
    pub(crate) fn kind(&self) -> HostKind {
        match &self.proof {
            TerminateProof::Identity(target) => target.host_kind,
            #[cfg(unix)]
            TerminateProof::Herdr(_) => HostKind::Herdr,
        }
    }
}
#[cfg(unix)]
impl<'a> HostTerminateWarrant<'a> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn from_operator_for_test(warrant: OperatorTerminateWarrant<'a>) -> Self {
        Self::from_operator(warrant)
    }

    pub(crate) fn from_operator(warrant: OperatorTerminateWarrant<'a>) -> Self {
        Self {
            proof: TerminateProof::Herdr(HerdrTermination::Checked(
                warrant.into_proof(),
                CloseAuthority::Operator,
            )),
        }
    }

    pub(crate) fn into_herdr(self) -> Option<HerdrTermination<'a>> {
        match self.proof {
            TerminateProof::Herdr(termination) => Some(termination),
            TerminateProof::Identity(_) => None,
        }
    }
}

/// A physical close reply retains every detail; only the service can confirm disappearance.
#[derive(Debug, PartialEq, Eq)]
pub enum HostTerminateEffect {
    Refused(HostRefusal),
    #[cfg(unix)]
    Close(HerdrTerminateResult),
}
