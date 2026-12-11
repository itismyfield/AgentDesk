//! #2049: helpers/utilities split out of `mod.rs` to keep the observability
//! façade focused on the public surface. Pure functions only — no globals,
//! no I/O. All call sites import via `super::*` re-export, so external
//! consumers see no API change.

use super::AGENT_QUALITY_EVENT_TYPES;

pub(super) fn normalize_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(super) fn normalize_quality_event_type(value: &str) -> Option<String> {
    let normalized = value.trim().to_ascii_lowercase().replace('-', "_");
    AGENT_QUALITY_EVENT_TYPES
        .iter()
        .any(|candidate| *candidate == normalized)
        .then_some(normalized)
}

pub(super) fn saturating_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}
