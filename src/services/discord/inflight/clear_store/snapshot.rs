//! Snapshot CAS clear of one exact captured row, reporting why a kept row stayed.

use super::*;

/// Why a snapshot clear removed or kept the row, with the row version it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotClearDetail {
    pub reason: &'static str,
    pub(in crate::services::discord) observed_save_generation: Option<u64>,
}

impl GuardedClearOutcome {
    #[cfg(unix)]
    pub(in crate::services::discord) fn retire_native_snapshot(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        settled: bool,
        before_remove: impl FnOnce(&InflightTurnState) -> bool,
    ) -> (Self, SnapshotClearDetail) {
        let matches = |current: &InflightTurnState| {
            current.hosted_execution_nonce == snapshot.hosted_execution_nonce
                && current.tmux_execution_nonce == snapshot.tmux_execution_nonce
                && match snapshot.hosted_execution_nonce.as_deref() {
                    Some(nonce) => !nonce.is_empty() && snapshot.tmux_execution_nonce.is_none(),
                    None => {
                        snapshot
                            .tmux_execution_nonce
                            .as_deref()
                            .is_some_and(|nonce| !nonce.is_empty())
                            && snapshot
                                .tmux_session_name
                                .as_deref()
                                .is_some_and(|name| !name.is_empty())
                            && current.tmux_session_name == snapshot.tmux_session_name
                    }
                }
        };
        Self::checked(provider, snapshot, settled, matches, before_remove)
    }

    pub(in crate::services::discord) fn for_downtime(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        accepts: impl FnOnce(&InflightTurnState) -> bool,
    ) -> Self {
        let matches = |row: &InflightTurnState| {
            row.restart_generation == snapshot.restart_generation
                && row.restart_attempt == snapshot.restart_attempt
                && accepts(row)
        };
        Self::checked(provider, snapshot, true, matches, |_| true).0
    }

    pub(in crate::services::discord) fn for_snapshot_with_detail(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
    ) -> (Self, SnapshotClearDetail) {
        Self::checked(provider, snapshot, false, |_| true, |_| true)
    }

    fn checked(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        settled: bool,
        matches: impl FnOnce(&InflightTurnState) -> bool,
        before_remove: impl FnOnce(&InflightTurnState) -> bool,
    ) -> (Self, SnapshotClearDetail) {
        let Some(root) = inflight_runtime_root() else {
            return (Self::Missing, detail("no_runtime_root", None));
        };
        clear_snapshot_checked(
            &root,
            provider,
            snapshot.channel_id,
            &InflightTurnIdentity::from_state(snapshot),
            (&snapshot.updated_at, snapshot.save_generation),
            (
                snapshot.effective_finalizer_turn_id(),
                Some(&InflightEpisodePin::from_state(snapshot)),
            ),
            (settled, matches, before_remove),
        )
    }
}

impl InflightTurnState {
    fn prior_drain_restart(&self) -> bool {
        self.drain_before(crate::services::discord::runtime_store::process_generation())
    }

    pub(in crate::services::discord) fn drain_before(&self, current: u64) -> bool {
        self.restart_mode == Some(InflightRestartMode::DrainRestart)
            && self
                .restart_generation
                .is_some_and(|generation| generation != 0 && generation < current)
    }
}

#[cfg(unix)]
impl InflightTurnState {
    pub fn watchdog_may_settle_restart(&self) -> bool {
        self.restart_mode.is_none()
            || (self.prior_drain_restart()
                && self.user_msg_id != 0
                && self
                    .hosted_execution_nonce
                    .as_ref()
                    .is_some_and(|nonce| !nonce.is_empty()))
    }
}

fn detail(reason: &'static str, observed_save_generation: Option<u64>) -> SnapshotClearDetail {
    SnapshotClearDetail {
        reason,
        observed_save_generation,
    }
}

/// Reads the row; a present but unreadable row is logged and reported as `row_read_failed`.
pub(super) fn read_row(
    provider: &ProviderKind,
    channel_id: u64,
    path: &std::path::Path,
) -> Result<String, &'static str> {
    fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            return "not_found";
        }
        warn_unreadable_row(provider, channel_id, "row_read_failed", &error);
        "row_read_failed"
    })
}

/// Parses the row; a malformed row is logged and reported as `row_parse_failed`.
pub(super) fn parse_row(
    provider: &ProviderKind,
    channel_id: u64,
    data: &str,
) -> Result<InflightTurnState, &'static str> {
    serde_json::from_str(data).map_err(|error| {
        warn_unreadable_row(provider, channel_id, "row_parse_failed", &error);
        "row_parse_failed"
    })
}

/// Guarded clears keep reporting such a row as `Missing`; this names why it was not removed.
fn warn_unreadable_row(
    provider: &ProviderKind,
    channel_id: u64,
    reason: &'static str,
    error: &dyn std::fmt::Display,
) {
    tracing::warn!(
        provider = %provider.as_str(),
        channel_id,
        reason,
        error = %error,
        "inflight guarded clear could not read the row; reporting it as missing"
    );
}

pub(super) fn clear_if_matches_generation_and_episode_in_root(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_finalizer_turn_id: u64,
    expected_generation: (&str, u64),
    expected_episode: Option<&super::super::InflightEpisodePin>,
) -> (GuardedClearOutcome, SnapshotClearDetail) {
    let accept = |_: &InflightTurnState| true;
    clear_snapshot_checked(
        root,
        provider,
        channel_id,
        expected,
        expected_generation,
        (expected_finalizer_turn_id, expected_episode),
        (false, accept, accept),
    )
}

fn clear_snapshot_checked(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_generation: (&str, u64),
    expected_pin: (u64, Option<&super::super::InflightEpisodePin>),
    runtime: (
        bool,
        impl FnOnce(&InflightTurnState) -> bool,
        impl FnOnce(&InflightTurnState) -> bool,
    ),
) -> (GuardedClearOutcome, SnapshotClearDetail) {
    use GuardedClearOutcome::{PlannedRestartSkipped, RebindOriginSkipped, UserMsgMismatch};
    let (receipt_committed, runtime_matches, before_remove) = runtime;
    let (expected_finalizer_turn_id, expected_episode) = expected_pin;
    let path = inflight_state_path(root, provider, channel_id);
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return (GuardedClearOutcome::IoError, detail("lock_failed", None));
    };
    let data = match read_row(provider, channel_id, &path) {
        Ok(data) => data,
        Err(reason) => return (GuardedClearOutcome::Missing, detail(reason, None)),
    };
    if super::super::raw_before_start_receipt(&data) {
        return (GuardedClearOutcome::IoError, detail("start_receipt", None));
    }
    let state = match parse_row(provider, channel_id, &data) {
        Ok(state) => state,
        Err(reason) => return (GuardedClearOutcome::Missing, detail(reason, None)),
    };
    let report = |outcome, why| (outcome, detail(why, Some(state.save_generation)));
    if state.restart_mode.is_some() && !(receipt_committed && state.prior_drain_restart()) {
        return report(PlannedRestartSkipped, "planned_restart");
    }
    if state.rebind_origin {
        return report(RebindOriginSkipped, "rebind_origin");
    }
    if !runtime_matches(&state) {
        return report(UserMsgMismatch, "native_runtime_changed");
    }
    if expected_episode.is_some_and(|episode| !episode.matches_state(&state)) {
        return report(UserMsgMismatch, "episode_pin_changed");
    }
    if expected_finalizer_turn_id == 0
        || !state.matches_finalizer_turn_id(expected_finalizer_turn_id)
        || !expected.matches_state(&state)
    {
        return report(UserMsgMismatch, "identity_changed");
    }
    if (state.updated_at.as_str(), state.save_generation) != expected_generation {
        return report(UserMsgMismatch, "snapshot_version_changed");
    }
    if !before_remove(&state) {
        return report(GuardedClearOutcome::IoError, "retirement_failed");
    }
    log_inflight_remove(
        provider,
        channel_id,
        state.user_msg_id,
        "clear_inflight_state_if_matches_identity_generation",
        &path,
    );
    match super::remove_row(&path) {
        Ok(GuardedClearOutcome::Cleared) => report(GuardedClearOutcome::Cleared, "cleared"),
        Ok(outcome) => report(outcome, "not_found"),
        Err(error) => {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id,
                expected_user_msg_id = expected.user_msg_id,
                expected_finalizer_turn_id,
                error = %error,
                "inflight generation-guarded clear remove_file failed; treating as IoError so sweeper retries"
            );
            report(GuardedClearOutcome::IoError, "remove_failed")
        }
    }
}
