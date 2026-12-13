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

use std::path::Path;

use super::{GuardedSaveOutcome, InflightTurnIdentity};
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
    super::anchor_repost::mutate_matching_row_in_root(
        root,
        provider,
        channel_id,
        expected,
        expected_turn_start_offset,
        |error| {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id,
                error = %error,
                "inflight relay-attempt bump failed; leaving on-disk row untouched"
            );
        },
        |row| row.recovery_relay_attempts = row.recovery_relay_attempts.saturating_add(1),
    )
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
        state.rebind_origin = true;
        save_inflight_state_in_root(temp.path(), &state).expect("seed");
        let identity = InflightTurnIdentity::from_state(&state);
        let bump = |offset| {
            bump_recovery_relay_attempts_if_matches_identity_in_root(
                temp.path(),
                &ProviderKind::Codex,
                state.channel_id,
                &identity,
                offset,
            )
        };

        for expected_attempts in 1..=3u32 {
            assert_eq!(bump(state.turn_start_offset), GuardedSaveOutcome::Saved);
            let row = read_row(temp.path(), state.channel_id).expect("row must remain");
            assert_eq!(row.recovery_relay_attempts, expected_attempts);
            assert_eq!(row.restart_mode, Some(InflightRestartMode::DrainRestart));
            assert!(row.rebind_origin);
            assert_eq!(row.current_msg_id, state.current_msg_id);
            assert_eq!(row.turn_start_offset, state.turn_start_offset);
        }

        let other_offset = state.turn_start_offset.unwrap() + 1;
        assert_eq!(bump(Some(other_offset)), GuardedSaveOutcome::SuccessorOwned);
        let row = read_row(temp.path(), state.channel_id).expect("row must remain");
        assert_eq!(row.recovery_relay_attempts, 3);
    }
}
