//! Opaque Herdr close proof; issuer policy stays with the parent.

#[cfg(unix)]
use super::herdr_terminate::{ExpiredBound, HerdrCloseProof, PlacedRecoveryWarrant};
#[cfg(unix)]
use crate::services::codex::herdr_turn::ChangedOptions;

#[cfg(unix)]
pub enum RetireFailure {
    Refused(String),
    Unconfirmed(String),
    Ended(String),
}

pub enum CloseAuthority {
    Operator,
    #[cfg(unix)]
    Replacement(ChangedOptions),
    #[cfg(unix)]
    Expired(ExpiredBound),
}

/// Proof that the existing owners cleared this exact target; one close consumes it.
#[cfg(unix)]
pub(crate) enum HerdrTermination<'a> {
    Checked(HerdrCloseProof<'a>, CloseAuthority),
    PlacedRecovery(PlacedRecoveryWarrant<'a>),
}
