use super::{IdentityError, quiet_peek};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupReach {
    Legacy,
    O,
    Unknown,
}

pub fn cleanup_reach(channel: u64) -> CleanupReach {
    if crate::services::tui_o::turn_mode::transcript_turns(channel) {
        return CleanupReach::O;
    }
    super::super::test_override::with_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return CleanupReach::Legacy;
        };
        match quiet_peek(snapshot, channel, snapshot.kind(channel)) {
            Ok(true) => CleanupReach::O,
            Ok(false) | Err(IdentityError::UnselectedTui | IdentityError::MissingSnapshot) => {
                CleanupReach::Legacy
            }
            Err(_) => CleanupReach::Unknown,
        }
    })
}
