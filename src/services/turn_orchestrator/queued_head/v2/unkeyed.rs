//! Exact no-key rollback evidence for native custody recovery.
use super::*;
use std::collections::HashSet;

const PER_ORIGINAL: usize = 64;

fn original(key: &AttemptRef) -> (u64, u64) {
    (key.identity.primary, key.identity.queued_generation)
}

impl SnapshotV2 {
    pub(super) fn remember_unkeyed_attempt(&mut self, key: &AttemptRef) {
        let same = |entry: &UnkeyedAttempt| original(&entry.key) == original(key);
        let mut count = self.closed.unkeyed().filter(|entry| same(entry)).count();
        self.closed.0.retain(|entry| {
            if count >= PER_ORIGINAL && matches!(entry, ClosedEntry::Unkeyed(u) if same(u)) {
                count -= 1;
                return false;
            }
            true
        });
        self.closed
            .0
            .push(ClosedEntry::Unkeyed(Box::new(UnkeyedAttempt {
                key: key.clone(),
            })));
    }

    pub(super) fn forget_departed_unkeyed_attempts(&mut self) {
        if self.closed.unkeyed().next().is_none() {
            return;
        }
        let waiting: HashSet<_> = self
            .items
            .iter()
            .map(|item| (item.message_id, item.queued_generation))
            .collect();
        self.closed.0.retain(|entry| !matches!(entry, ClosedEntry::Unkeyed(u) if !waiting.contains(&original(&u.key))));
    }
}
