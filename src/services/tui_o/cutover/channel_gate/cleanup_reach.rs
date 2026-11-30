//! Which deletion policy a common Discord cleanup applies to a channel, apart from body delivery.
use super::{Evidence, IdentityError, Use, decide_with_snapshot};
use crate::services::agent_protocol::RuntimeHandoffKind;

/// The cleanup policy a channel needs; Legacy keeps today's cleanup and grants no body permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupReach {
    Legacy,
    O,
    /// Ownership is undecided, so cleanup reads O's wider evidence.
    Unknown,
}

/// Peeks ownership without claiming a body or raising an alarm. A channel with no row kind is
/// judged with its boot kind, so a released or deferred adoption stays Legacy.
pub fn cleanup_reach(channel: u64, row_kind: Option<RuntimeHandoffKind>) -> CleanupReach {
    if crate::services::tui_o::turn_mode::transcript_turns(channel) {
        return CleanupReach::O;
    }
    super::super::test_override::with_channels(|snapshot| {
        let Some(snapshot) = snapshot else {
            return CleanupReach::Legacy;
        };
        let kind = row_kind.filter(|kind| *kind != RuntimeHandoffKind::ProcessBackend).or_else(|| snapshot.kind(channel));
        let peeked = decide_with_snapshot(
            Some(snapshot),
            channel,
            Use::Peek,
            None,
            Evidence::default(),
            || kind,
        );
        match peeked {
            Ok(peeked) if peeked.owned => CleanupReach::O,
            Ok(_) | Err(IdentityError::UnselectedTui | IdentityError::MissingSnapshot) => {
                CleanupReach::Legacy
            }
            Err(_) => CleanupReach::Unknown,
        }
    })
}
