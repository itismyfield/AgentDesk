//! Operator-close proof and replies; only the parent can issue the proof.

use crate::services::session_host::{HerdrGateRefusal, HerdrTarget};

/// Explicit operator intent bound to one gate; a cancel warrant cannot convert into it.
pub struct OperatorTerminateWarrant<'a> {
    pub(super) target: HerdrTarget,
    pub(super) fence: Option<&'a crate::services::session_host::TerminationFence>,
    pub(super) placed:
        Option<crate::services::session_host::herdr_gate::placed_pending::PlacedPendingClose>,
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
    pub(crate) fn into_parts(
        self,
    ) -> (
        HerdrTarget,
        Option<&'a crate::services::session_host::TerminationFence>,
        Option<crate::services::session_host::herdr_gate::placed_pending::PlacedPendingClose>,
    ) {
        (self.target, self.fence, self.placed)
    }
}
