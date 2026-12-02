//! #3293 verify r1 (finding 1): restart-budget counter persistence that works
//! on restart-marked rows.
//!
//! The #3293 carrier row is re-marked `DrainRestart` by
//! `mark_restart_mode_blocking` on EVERY shutdown, so at recovery
//! time its on-disk form always has `restart_mode = Some(..)`. The generic
//! [`super::save_inflight_state_if_matches_identity`] guard refuses any write
//! to such a row (and to `user_msg_id == 0` TUI-direct rows), which made the
//! `PreserveAndCount` disposition a permanent no-op: `recovery_relay_attempts`
//! stayed 0 forever and `ClearBudgetExhausted` was unreachable on exactly the
//! row class the budget exists for.
//!
//! This module adds a narrow read-modify-write that increments ONLY the
//! counter on the on-disk row (preserving `restart_mode`, `rebind_origin`,
//! and every other field as-is), gated by the same strong turn identity
//! (`user_msg_id` + `started_at` + `tmux_session_name`, plus
//! `turn_start_offset` for TUI-direct disambiguation). The original guard's
//! purpose — never clobber a different turn's row — is kept: a newer turn or
//! a fresh rebind row has a different identity and is refused.

use std::fs;
use std::path::Path;

use super::{GuardedSaveOutcome, InflightTurnIdentity, InflightTurnState};
use crate::services::provider::ProviderKind;

/// Increment `recovery_relay_attempts` on the on-disk inflight row for
/// `(provider, channel_id)` when it still matches `expected`. Unlike the full
/// guarded save this NEVER rejects restart-marked / rebind-origin /
/// TUI-direct rows by marker alone — only identity decides, because the write
/// preserves the on-disk row (markers included) and bumps a single counter.
pub(in crate::services::discord) fn bump_recovery_relay_attempts_if_matches_identity(
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_start_offset: Option<u64>,
) -> GuardedSaveOutcome {
    let Some(root) = super::inflight_runtime_root() else {
        return GuardedSaveOutcome::IoError;
    };
    bump_recovery_relay_attempts_if_matches_identity_in_root(
        &root,
        provider,
        channel_id,
        expected,
        expected_turn_start_offset,
    )
}

/// Root-explicit inner form for unit tests (avoids `AGENTDESK_ROOT_DIR` env
/// races, same pattern as the other `_in_root` helpers in this subtree).
pub(in crate::services::discord) fn bump_recovery_relay_attempts_if_matches_identity_in_root(
    root: &Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_turn_start_offset: Option<u64>,
) -> GuardedSaveOutcome {
    let path = super::inflight_state_path(root, provider, channel_id);
    // Same sidecar flock as the rest of the module: hold it across the read
    // AND the write so a concurrent clear/save cannot interleave.
    let Ok(_lock) = super::lock_inflight_state_path(&path) else {
        return GuardedSaveOutcome::IoError;
    };
    // Row already cleared (delivered / force-cleared) → never resurrect.
    let Ok(data) = fs::read_to_string(&path) else {
        return GuardedSaveOutcome::RowAbsent;
    };
    let Ok(mut on_disk) = serde_json::from_str::<InflightTurnState>(&data) else {
        // Malformed row: do not clobber — the loader eviction path GCs it.
        return GuardedSaveOutcome::AuthorityPinned;
    };
    // Strong identity: user_msg_id + started_at + tmux_session_name must all
    // match the turn whose relay just failed. Restart/rebind markers are NOT
    // grounds for refusal here — they are preserved verbatim below.
    if !expected.matches_state(&on_disk) {
        return GuardedSaveOutcome::SuccessorOwned;
    }
    if let Some(expected_offset) = expected_turn_start_offset {
        if on_disk.turn_start_offset != Some(expected_offset) {
            return GuardedSaveOutcome::SuccessorOwned;
        }
    } else if expected.user_msg_id == 0 && on_disk.turn_start_offset.is_some() {
        // TUI-direct turns (`user_msg_id == 0`) collide on `started_at`'s
        // 1-second resolution; without an offset to compare we cannot prove
        // this is the same turn, so refuse rather than count a stranger's row.
        return GuardedSaveOutcome::Unnameable;
    }
    on_disk.recovery_relay_attempts = on_disk.recovery_relay_attempts.saturating_add(1);
    on_disk.ensure_finalizer_turn_id();
    on_disk.updated_at = super::now_string();
    if super::bump_save_generation_for_write(&path, &mut on_disk).is_err() {
        return GuardedSaveOutcome::AuthorityPinned;
    }
    let Ok(json) = serde_json::to_string_pretty(&on_disk) else {
        return GuardedSaveOutcome::IoError;
    };
    match super::store::publish_row(&path, &json) {
        Ok(()) => GuardedSaveOutcome::Saved,
        Err(error) => {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id,
                error = %error,
                "inflight relay-attempt bump failed; leaving on-disk row untouched"
            );
            GuardedSaveOutcome::IoError
        }
    }
}

#[cfg(test)]
mod tests {
    //! Red-green coverage for the #3297 adversarial finding 1 blind spot:
    //! "counter increment WRITE succeeds on a restart-marked row".
    //!
    //! Hermetic by construction: rows are written/read with the root-explicit
    //! save + a direct file parse (NOT `load_inflight_states_from_root`, whose
    //! eviction side-effect consults the env-global generation counter — the
    //! #3293 scope-(a) parallel-test race this PR deliberately avoids adding
    //! to). `restart_mode` is set directly for the same reason
    //! (`set_restart_mode` stamps `restart_generation` from the env root).
    use std::path::Path;

    use tempfile::TempDir;

    use super::super::{
        GuardedSaveOutcome, InflightTurnIdentity, InflightTurnState, inflight_state_path,
        save_inflight_state_in_root,
    };
    use super::bump_recovery_relay_attempts_if_matches_identity_in_root;
    use crate::domain::lifecycle::InflightRestartMode;
    use crate::services::provider::ProviderKind;

    fn make_state(channel_id: u64) -> InflightTurnState {
        InflightTurnState::new(
            ProviderKind::Codex,
            channel_id,
            Some("adk-cdx".to_string()),
            7,
            42,
            43,
            "hello".to_string(),
            Some("session-3293".to_string()),
            Some(format!("AgentDesk-codex-adk-cdx-{channel_id}")),
            Some("/tmp/out.jsonl".to_string()),
            Some("/tmp/in.fifo".to_string()),
            0,
        )
    }

    fn read_row(root: &Path, channel_id: u64) -> Option<InflightTurnState> {
        let path = inflight_state_path(root, &ProviderKind::Codex, channel_id);
        let content = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&content).ok()
    }

    /// Three consecutive boot failures must accumulate to the budget value —
    /// the counter is monotonic across re-marked boots, so
    /// `ClearBudgetExhausted` is actually reachable now.
    #[test]
    fn bump_accumulates_across_remarked_boots() {
        let temp = TempDir::new().unwrap();
        let mut state = make_state(932_942);
        state.restart_mode = Some(InflightRestartMode::DrainRestart);
        save_inflight_state_in_root(temp.path(), &state).expect("seed");
        let identity = InflightTurnIdentity::from_state(&state);

        for expected_attempts in 1..=3u32 {
            assert_eq!(
                bump_recovery_relay_attempts_if_matches_identity_in_root(
                    temp.path(),
                    &ProviderKind::Codex,
                    state.channel_id,
                    &identity,
                    state.turn_start_offset,
                ),
                GuardedSaveOutcome::Saved,
            );
            let row = read_row(temp.path(), state.channel_id).expect("row must remain");
            assert_eq!(row.recovery_relay_attempts, expected_attempts);
        }
    }
}
