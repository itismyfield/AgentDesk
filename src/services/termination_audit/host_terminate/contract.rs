//! Opaque host-close proof and reply data; issuer policy stays with the parent.

use std::borrow::Cow;

#[cfg(unix)]
use super::herdr_terminate::{HerdrCloseProof, HerdrTerminateResult, OperatorTerminateWarrant};
#[cfg(unix)]
use crate::services::codex::herdr_turn::ChangedOptions;
#[cfg(unix)]
use crate::services::provider::ProviderKind;
#[cfg(unix)]
use crate::services::session_host::{HerdrTarget, TerminationFence};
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
    pub(super) provider: ProviderKind,
    pub(super) target: HerdrTarget,
}

pub(super) enum TerminateProof<'a> {
    Identity(Cow<'a, HostedRuntimeLocator>),
    #[cfg(unix)]
    Operator(OperatorTerminateWarrant<'a>),
    #[cfg(unix)]
    Replacement(ChangedOptions, &'a TerminationFence),
    #[cfg(unix)]
    Expired(ExpiredBound, &'a TerminationFence),
}

impl HostTerminateWarrant<'_> {
    pub(crate) fn kind(&self) -> HostKind {
        match &self.proof {
            TerminateProof::Identity(target) => target.host_kind,
            #[cfg(unix)]
            TerminateProof::Operator(_)
            | TerminateProof::Replacement(..)
            | TerminateProof::Expired(..) => HostKind::Herdr,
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
            proof: TerminateProof::Operator(warrant),
        }
    }

    pub(crate) fn into_herdr(self) -> Option<(HerdrCloseProof<'a>, CloseAuthority)> {
        match self.proof {
            TerminateProof::Operator(warrant) => {
                Some((warrant.into_proof(), CloseAuthority::Operator))
            }
            TerminateProof::Replacement(proof, fence) => Some((
                HerdrCloseProof::Recorded(proof.target().clone(), Some(fence)),
                CloseAuthority::Replacement(proof),
            )),
            TerminateProof::Expired(proof, fence) => Some((
                HerdrCloseProof::Recorded(proof.target.clone(), Some(fence)),
                CloseAuthority::Expired(proof),
            )),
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
