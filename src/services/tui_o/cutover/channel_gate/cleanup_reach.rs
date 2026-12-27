use super::{IdentityError, quiet_peek};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupReach {
    Legacy,
    O,
    Unknown,
}

pub fn cleanup_reach(channel: u64) -> CleanupReach {
    if crate::services::tui_o::turn_mode::confirmed(channel) {
        return CleanupReach::O;
    }
    match quiet_peek(channel) {
        Ok(true) => CleanupReach::O,
        Ok(false) | Err(IdentityError::UnselectedTui | IdentityError::MissingSnapshot) => {
            CleanupReach::Legacy
        }
        Err(_) => CleanupReach::Unknown,
    }
}
