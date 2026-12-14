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
    pub fn for_native_snapshot_with_detail(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        receipt_committed: bool,
    ) -> (Self, SnapshotClearDetail) {
        Self::checked(provider, snapshot, receipt_committed, |current| {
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
        })
    }

    pub(in crate::services::discord) fn for_downtime(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
    ) -> Self {
        Self::checked(provider, snapshot, true, |current| {
            current
                .resumable_downtime(crate::services::discord::runtime_store::process_generation())
                && current.restart_generation == snapshot.restart_generation
                && current.restart_attempt == snapshot.restart_attempt
        })
        .0
    }

    pub(in crate::services::discord) fn for_snapshot_with_detail(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
    ) -> (Self, SnapshotClearDetail) {
        Self::checked(provider, snapshot, false, |_| true)
    }

    fn checked(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        settled: bool,
        matches: impl FnOnce(&InflightTurnState) -> bool,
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
            (settled, matches),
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
    clear_snapshot_checked(
        root,
        provider,
        channel_id,
        expected,
        expected_generation,
        (expected_finalizer_turn_id, expected_episode),
        (false, |_: &InflightTurnState| true),
    )
}

fn clear_snapshot_checked(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_generation: (&str, u64),
    expected_pin: (u64, Option<&super::super::InflightEpisodePin>),
    runtime: (bool, impl FnOnce(&InflightTurnState) -> bool),
) -> (GuardedClearOutcome, SnapshotClearDetail) {
    let (receipt_committed, runtime_matches) = runtime;
    let (expected_updated_at, expected_save_generation) = expected_generation;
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
    let observed = Some(state.save_generation);
    if state.restart_mode.is_some() && !(receipt_committed && state.prior_drain_restart()) {
        return (
            GuardedClearOutcome::PlannedRestartSkipped,
            detail("planned_restart", observed),
        );
    }
    if state.rebind_origin {
        return (
            GuardedClearOutcome::RebindOriginSkipped,
            detail("rebind_origin", observed),
        );
    }
    let mismatch = if !runtime_matches(&state) {
        Some("native_runtime_changed")
    } else if expected_episode.is_some_and(|episode| !episode.matches_state(&state)) {
        Some("episode_pin_changed")
    } else if expected_finalizer_turn_id == 0
        || !state.matches_finalizer_turn_id(expected_finalizer_turn_id)
        || !expected.matches_state(&state)
    {
        Some("identity_changed")
    } else if state.updated_at != expected_updated_at
        || state.save_generation != expected_save_generation
    {
        Some("snapshot_version_changed")
    } else {
        None
    };
    if let Some(reason) = mismatch {
        return (
            GuardedClearOutcome::UserMsgMismatch,
            detail(reason, observed),
        );
    }
    log_inflight_remove(
        provider,
        channel_id,
        state.user_msg_id,
        "clear_inflight_state_if_matches_identity_generation",
        &path,
    );
    match super::remove_row(&path) {
        Ok(GuardedClearOutcome::Cleared) => {
            (GuardedClearOutcome::Cleared, detail("cleared", observed))
        }
        Ok(outcome) => (outcome, detail("not_found", observed)),
        Err(error) => {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id,
                expected_user_msg_id = expected.user_msg_id,
                expected_finalizer_turn_id,
                error = %error,
                "inflight generation-guarded clear remove_file failed; treating as IoError so sweeper retries"
            );
            (
                GuardedClearOutcome::IoError,
                detail("remove_failed", observed),
            )
        }
    }
}
