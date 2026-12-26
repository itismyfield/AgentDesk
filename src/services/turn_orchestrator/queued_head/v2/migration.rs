use super::*;

/// Settle time of a legacy terminal identity; the first tick anchors its 24h window.
pub(super) const UNANCHORED: u64 = u64::MAX;

/// Starts the retention window of terminals restored without a settle time.
pub(super) fn anchor_terminals(snapshot: &mut SnapshotV2, now: u64) {
    for terminal in snapshot.closed.terminals_mut() {
        if terminal.settled_at_ms == UNANCHORED {
            terminal.settled_at_ms = now;
        }
    }
}

#[cfg(test)]
#[path = "migration_tests.rs"]
mod tests;
