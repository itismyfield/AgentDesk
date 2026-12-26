#[cfg(unix)]
use super::{
    ExpiredBound,
    herdr_terminate::{HerdrCloseProof, PlacedRecoveryWarrant},
};
#[cfg(unix)]
use crate::services::codex::hosted_turn::ChangedOptions;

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

#[cfg(unix)]
pub(crate) enum HerdrTermination<'a> {
    Checked(HerdrCloseProof<'a>, CloseAuthority),
    PlacedRecovery(PlacedRecoveryWarrant<'a>),
}
