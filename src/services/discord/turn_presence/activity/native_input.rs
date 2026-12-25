//! How recently a native source was written.
use super::InputFacts;
use std::time::{Instant, SystemTime};

/// The file's last write as a monotonic instant, so a restart does not read an old turn as fresh.
pub(super) fn modified_at(facts: &InputFacts) -> Option<Instant> {
    let modified = std::fs::metadata(&facts.binding().source.path)
        .and_then(|meta| meta.modified())
        .ok()?;
    let age = SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default();
    Instant::now().checked_sub(age)
}
