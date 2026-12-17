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
        let nonce = snapshot.hosted_execution_nonce.as_deref();
        let matches = |row: &InflightTurnState| {
            nonce.is_some_and(|n| !n.is_empty()) && row.hosted_execution_nonce.as_deref() == nonce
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

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum NativeProjectionRetirement {
    Retired,
    Superseded,
    Unconfirmed,
}

#[cfg(unix)]
impl InflightTurnState {
    pub(in crate::services::discord) fn retire_native_projection(
        &self,
        runtime_base: &std::path::Path,
        provider: &ProviderKind,
        stage: Option<blake3::Hash>,
        relation: impl FnOnce(&InflightTurnState) -> Option<std::cmp::Ordering>,
    ) -> Result<NativeProjectionRetirement, String> {
        use crate::services::discord::runtime_store::durable_publish::{
            FlushStatus, flush_chain_before_publish,
        };
        use NativeProjectionRetirement::{Retired, Superseded, Unconfirmed};
        use std::io::Read;

        let root = runtime_base.join("runtime/discord_inflight");
        let path = inflight_state_path(&root, provider, self.channel_id);
        let parent = path.parent().ok_or("native projection directory missing")?;
        match parent.canonicalize() {
            Ok(actual) if actual != parent => {
                return Err("native projection path escaped its root".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Unconfirmed),
            Err(error) => return Err(format!("resolve native projection directory: {error}")),
        }
        let _lock = lock_inflight_state_path(&path)?;
        let stage = stage.map(|effect| staged_path(&path, effect));
        let live = open_native_projection(&path)?;
        let staged = live.is_none();
        let opened = match &stage {
            Some(stage) if staged => open_native_projection(stage)?,
            _ => live,
        };
        let Some(mut projection) = opened else {
            return Ok(Unconfirmed);
        };
        let mut data = String::new();
        projection
            .read_to_string(&mut data)
            .map_err(|error| format!("read native projection: {error}"))?;
        let current = super::super::finalizer_identity::parse_inflight_state_content(&data)
            .map_err(|error| format!("decode native projection: {error}"))?;
        if super::super::raw_before_start_receipt(&data) {
            return Ok(Unconfirmed);
        }
        let pin = InflightEpisodePin::from_state(self);
        match relation(&current) {
            Some(std::cmp::Ordering::Greater) if !staged => {
                projection
                    .sync_all()
                    .map_err(|error| format!("sync native successor projection: {error}"))?;
                return match flush_chain_before_publish(runtime_base, &path) {
                    FlushStatus::Flushed => Ok(Superseded),
                    status => Err(format!(
                        "native successor projection durability: {status:?}"
                    )),
                };
            }
            Some(std::cmp::Ordering::Equal)
                if pin.matches_state(&current)
                    && current.save_generation == self.save_generation
                    && current.updated_at == self.updated_at => {}
            _ => return Ok(Unconfirmed),
        }
        if let Some(stage) = stage {
            if !staged {
                if open_native_projection(&stage)?.is_some() {
                    return Err("native projection stage already exists".into());
                }
                projection.sync_all().map_err(|error| error.to_string())?;
                fs::rename(&path, &stage).map_err(|error| error.to_string())?;
            }
            return match flush_chain_before_publish(runtime_base, &path) {
                FlushStatus::Flushed => {
                    super::super::row_removed::removed(&path, Some(pin));
                    Ok(Retired)
                }
                status => Err(format!("native projection stage durability: {status:?}")),
            };
        }
        match super::remove_locked_row(&path, Some((runtime_base, pin))) {
            Ok(GuardedClearOutcome::Cleared) => Ok(Retired),
            Ok(_) => Ok(Unconfirmed),
            Err(error) => Err(format!("retire native projection: {error}")),
        }
    }

    pub(in crate::services::discord) fn discard_staged_projection(
        &self,
        runtime_base: &std::path::Path,
        provider: &ProviderKind,
        effect: blake3::Hash,
    ) -> Result<(), String> {
        let root = runtime_base.join("runtime/discord_inflight");
        let path = inflight_state_path(&root, provider, self.channel_id);
        let _lock = lock_inflight_state_path(&path)?;
        match fs::remove_file(staged_path(&path, effect)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.to_string()),
            _ => {
                crate::services::discord::runtime_store::durable_publish::fsync_parent_and_ancestors(
                    &path,
                )
                .map_err(|error| error.to_string())
            }
        }
    }
}

#[cfg(unix)]
fn staged_path(path: &std::path::Path, effect: blake3::Hash) -> std::path::PathBuf {
    path.with_extension(format!("json.{effect}.retiring"))
}

#[cfg(unix)]
fn open_native_projection(path: &std::path::Path) -> Result<Option<fs::File>, String> {
    use std::os::unix::fs::OpenOptionsExt;

    let projection = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(projection) => projection,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("open native projection: {error}")),
    };
    if !projection
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err("native projection is not a regular file".into());
    }
    Ok(Some(projection))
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
