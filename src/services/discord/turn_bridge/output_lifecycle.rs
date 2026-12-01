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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_output_owner_is_absent_for_bridge_owned_delivery() {
        use BridgeOutputOwner::{StandbyRelay, WatcherRelay};

        for (standby, delegated, expected_owner, expected_skip_cleanup) in [
            (false, false, None, None),
            (true, false, Some(StandbyRelay), Some(false)),
            (true, true, Some(WatcherRelay), Some(true)),
        ] {
            let owner = classify_bridge_output_owner(standby, delegated);
            assert_eq!(
                owner, expected_owner,
                "standby={standby}, delegated={delegated}"
            );
            assert_eq!(
                owner.map(BridgeOutputOwner::skips_bridge_spinner_cleanup),
                expected_skip_cleanup
            );
        }
    }

}
