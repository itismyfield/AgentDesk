//! Episode-identity predicates for writers that read or rewrite another persisted row.

use super::*;

#[cfg(test)]
#[path = "nonce_collision_tests.rs"]
mod nonce_collision_tests;

impl InflightTurnState {
    /// Exact `Option` equality with the nonce a turn captured when it started; `None` matches only
    /// `None`. An empty nonce counts as `None`, as `CancelToken::from_persisted_turn_nonce` reads it.
    pub fn owned_by_turn_nonce(&self, captured: Option<&str>) -> bool {
        let own = self.turn_nonce.as_deref().filter(|nonce| !nonce.is_empty());
        own == captured.filter(|nonce| !nonce.is_empty())
    }
}

/// Reloads under the caller's lock and refuses a successor episode's row before any field of it
/// is merged, copied or written back.
pub(super) fn read_owned_row_for_guarded_write(
    path: &Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    captured_nonce: Option<&str>,
    caller: &'static str,
) -> Result<InflightTurnState, GuardedSaveOutcome> {
    let row = read_inflight_state_for_guarded_write(path, provider, channel_id, expected, caller)?;
    if !row.owned_by_turn_nonce(captured_nonce) {
        tracing::info!(
            provider = %provider.as_str(),
            channel_id,
            caller,
            snapshot_identity = ?expected,
            "guarded inflight write skipped because another episode's nonce owns the durable row"
        );
        return Err(GuardedSaveOutcome::SuccessorOwned);
    }
    Ok(row)
}

pub(super) fn identity_matches_with_offset_guard(
    expected: &InflightTurnIdentity,
    expected_turn_start_offset: Option<u64>,
    captured_nonce: Option<&str>,
    state: &InflightTurnState,
) -> bool {
    if !expected.matches_state(state) || !state.owned_by_turn_nonce(captured_nonce) {
        return false;
    }
    // Anchor bind/reuse reads or rewrites another persisted row. For synthetic
    // id-0 rows, fail closed unless BOTH sides carry the birth offset and it
    // matches. This is stricter than the delivery-lease id-0 degenerate fallback,
    // which is transport-level dedup only and never authorizes row mutation.
    if expected.user_msg_id == 0 {
        return matches!(
            (expected_turn_start_offset, state.turn_start_offset),
            (Some(expected_offset), Some(actual_offset)) if expected_offset == actual_offset
        );
    }
    if let Some(expected_offset) = expected_turn_start_offset {
        state.turn_start_offset == Some(expected_offset)
    } else {
        true
    }
}
