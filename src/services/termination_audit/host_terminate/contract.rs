#[cfg(unix)]
pub struct ExpiredBound(pub(super) ());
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
