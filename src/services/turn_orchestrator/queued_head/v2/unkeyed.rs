//! Exact no-key rollback evidence for native custody recovery.
use super::*;
use std::collections::HashSet;

const PER_ORIGINAL: usize = 64;

fn original(key: &AttemptRef) -> (u64, u64) {
    (key.identity.primary, key.identity.queued_generation)
}

impl SnapshotV2 {
    pub(super) fn remember_unkeyed_attempt(&mut self, key: &AttemptRef) {
        self.unkeyed_attempts
            .push(UnkeyedAttempt { key: key.clone() });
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

    pub(super) fn forget_departed_unkeyed_attempts(&mut self) {
        if self.unkeyed_attempts.is_empty() {
            return;
        }
        let waiting: HashSet<_> = self
            .items
            .iter()
            .map(|item| (item.message_id, item.queued_generation))
            .collect();
        self.unkeyed_attempts
            .retain(|entry| waiting.contains(&original(&entry.key)));
    }
}
