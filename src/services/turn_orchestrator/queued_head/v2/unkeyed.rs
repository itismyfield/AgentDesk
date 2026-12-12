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
        let namespace = self.namespace.as_deref();
        self.unkeyed_attempts.retain(|entry| {
            waiting.contains(&original(&entry.key)) || awaits_no_key(namespace, &entry.key)
        });
    }
}

#[cfg(unix)]
fn awaits_no_key(namespace: Option<&str>, key: &AttemptRef) -> bool {
    use crate::services::tui_input::human_frame::history::v2::Registry;
    let Some(namespace) = namespace else {
        return false;
    };
    match (serde_json::to_value(key), Registry::runtime()) {
        (Ok(key), Ok(history)) => history.awaits_native_no_key(namespace, &key),
        _ => true,
    }
}

#[cfg(not(unix))]
fn awaits_no_key(_: Option<&str>, _: &AttemptRef) -> bool {
    false
}
