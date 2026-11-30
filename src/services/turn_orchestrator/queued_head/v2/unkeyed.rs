//! Exact no-key rollback evidence for native custody recovery.
use super::*;
use std::collections::HashSet;

const KEEP_MS: u64 = 86_400_000;
const PER_ORIGINAL: usize = 64;

fn original(key: &AttemptRef) -> (u64, u64) {
    (key.identity.primary, key.identity.queued_generation)
}

fn queued(snapshot: &SnapshotV2) -> HashSet<(u64, u64)> {
    snapshot
        .items
        .iter()
        .map(|item| (item.message_id, item.queued_generation))
        .collect()
}

impl SnapshotV2 {
    pub(super) fn remember_unkeyed_attempt(&mut self, key: &AttemptRef, now: u64) {
        self.unkeyed_attempts.push(UnkeyedAttempt {
            key: key.clone(),
            at_ms: now,
        });
        let mut remaining = PER_ORIGINAL;
        self.unkeyed_attempts.reverse();
        self.unkeyed_attempts.retain(|entry| {
            if original(&entry.key) != original(key) {
                return true;
            }
            let keep = remaining > 0;
            remaining = remaining.saturating_sub(1);
            keep
        });
        self.unkeyed_attempts.reverse();
    }

    /// Starts the evidence retention window in the same commit that removes the original.
    pub(super) fn mark_unkeyed_departures(&mut self, previous: &Self) {
        if self.unkeyed_attempts.is_empty() {
            return;
        }
        let before = queued(previous);
        let after = queued(self);
        let now = super::origin::now_ms();
        for entry in &mut self.unkeyed_attempts {
            let id = original(&entry.key);
            if before.contains(&id) && !after.contains(&id) {
                entry.at_ms = now;
            }
        }
    }

    pub(super) fn forget_unkeyed_attempts(&mut self, now: u64) {
        if self.unkeyed_attempts.is_empty() {
            return;
        }
        let waiting = queued(self);
        self.unkeyed_attempts.retain(|entry| {
            waiting.contains(&original(&entry.key)) || now.saturating_sub(entry.at_ms) < KEEP_MS
        });
    }
}
