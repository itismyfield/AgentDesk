#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeOutputOwner {
    /// Watcher already owns live assistant relay for this turn; bridge must not
    /// duplicate the terminal response.
    WatcherRelay,
    /// Standby relay owns the JSONL -> Discord delivery path for this turn.
    StandbyRelay,
}

pub fn classify_bridge_output_owner(
    standby_relay_owns_output: bool,
    bridge_relay_delegated_to_watcher: bool,
) -> Option<BridgeOutputOwner> {
    if bridge_relay_delegated_to_watcher {
        Some(BridgeOutputOwner::WatcherRelay)
    } else if standby_relay_owns_output {
        Some(BridgeOutputOwner::StandbyRelay)
    } else {
        None
    }
}

impl BridgeOutputOwner {
    pub(super) fn skips_bridge_spinner_cleanup(self) -> bool {
        matches!(self, BridgeOutputOwner::WatcherRelay)
    }
}
