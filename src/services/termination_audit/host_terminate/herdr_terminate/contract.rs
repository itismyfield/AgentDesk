use crate::services::session_host::herdr_gate::placed_pending::{
    PlacedPendingClose, PlacedPendingRecovery,
};
use crate::services::session_host::{HerdrGateRefusal, HerdrTarget, TerminationFence};

pub struct OperatorTerminateWarrant<'a> {
    pub(super) proof: HerdrCloseProof<'a>,
}

pub struct ExpiredBound {
    pub(in super::super) codex: bool,
    pub(in super::super) target: Option<HerdrTarget>,
}

pub(crate) enum HerdrCloseProof<'a> {
    Recorded(HerdrTarget, Option<&'a TerminationFence>),
    Placed(Box<PlacedPendingClose>, &'a TerminationFence),
}

pub(crate) struct PlacedRecoveryWarrant<'a> {
    pub(crate) proof: Box<PlacedPendingRecovery>,
    pub(crate) fence: &'a TerminationFence,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TerminateRefusal {
    Disabled,
    Gate(HerdrGateRefusal),
}

#[derive(Debug, PartialEq, Eq)]
pub enum HerdrTerminateResult {
    Refused(TerminateRefusal),
    Acknowledged,
    NotSent(String),
    Indeterminate(String),
    ConfirmationRequired,
}

impl<'a> OperatorTerminateWarrant<'a> {
    pub(crate) fn into_proof(self) -> HerdrCloseProof<'a> {
        self.proof
    }
}
