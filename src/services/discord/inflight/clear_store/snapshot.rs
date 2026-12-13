//! Snapshot CAS clear of one exact captured row, reporting why a kept row stayed.

use super::*;
use crate::services::discord::runtime_store::durable_publish::{
    FlushStatus, flush_chain_before_publish,
};

/// Why a snapshot clear removed or kept the row, with the row version it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotClearDetail {
    pub reason: &'static str,
    pub(in crate::services::discord) observed_save_generation: Option<u64>,
    pub(in crate::services::discord) durable_successor: bool,
}

struct NativeSnapshot<'a> {
    row: &'a InflightTurnState,
    durable_root: &'a Path,
    effect: blake3::Hash,
}

fn retiring_path(path: &Path, effect: blake3::Hash) -> PathBuf {
    path.with_extension(format!("json.{}.retiring", effect.to_hex()))
}

fn exact_retirement_row(expected: &InflightTurnState, current: &InflightTurnState) -> bool {
    !current.runtime_kind_unknown_on_disk
        && serde_json::to_value(expected).is_ok_and(|expected| {
            serde_json::to_value(current).is_ok_and(|current| current == expected)
        })
}

fn canonical_row_directory(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| parent.canonicalize().as_deref().ok() == Some(parent))
}

impl GuardedClearOutcome {
    #[cfg(unix)]
    pub fn for_native_snapshot_with_detail(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        receipt_committed: bool,
    ) -> (Self, SnapshotClearDetail) {
        Self::checked(
            provider,
            snapshot,
            None,
            (receipt_committed, |current: &InflightTurnState| {
                snapshot
                    .hosted_execution_nonce
                    .as_ref()
                    .is_some_and(|nonce| !nonce.is_empty())
                    && current.hosted_execution_nonce == snapshot.hosted_execution_nonce
            }),
        )
    }

    pub(in crate::services::discord) fn for_downtime(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
    ) -> Self {
        Self::checked(
            provider,
            snapshot,
            None,
            (true, |current: &InflightTurnState| {
                current.resumable_downtime(
                    crate::services::discord::runtime_store::process_generation(),
                ) && current.restart_generation == snapshot.restart_generation
                    && current.restart_attempt == snapshot.restart_attempt
            }),
        )
        .0
    }

    #[cfg(unix)]
    pub(in crate::services::discord) fn for_committed_snapshot(
        base: &Path,
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        receipt: &crate::services::discord::receipt_settle::NativeReceiptCommitted,
        effect: blake3::Hash,
    ) -> (Self, SnapshotClearDetail) {
        if snapshot.provider_kind().as_ref() != Some(provider) || !receipt.matches(snapshot) {
            return (Self::UserMsgMismatch, detail("receipt_mismatch", None));
        }
        let native = NativeSnapshot {
            row: snapshot,
            durable_root: base,
            effect,
        };
        Self::checked(provider, snapshot, Some(native), (true, |_| true))
    }

    #[cfg(unix)]
    pub(in crate::services::discord) fn discard_retired_snapshot(
        base: &Path,
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        effect: blake3::Hash,
    ) -> Result<(), String> {
        let channel = snapshot.channel_id;
        let path = inflight_state_path(&base.join("runtime/discord_inflight"), provider, channel);
        if !canonical_row_directory(&path) {
            return Err("unverified retired projection directory".into());
        }
        let _lock = lock_inflight_state_path(&path)?;
        let retired = retiring_path(&path, effect);
        match read_snapshot(provider, channel, &retired, true) {
            Ok((data, _opened)) => {
                let state =
                    parse_inflight_state_content(&data).map_err(|error| error.to_string())?;
                if super::super::raw_before_start_receipt(&data)
                    || !exact_retirement_row(snapshot, &state)
                {
                    return Err("retired projection does not match its committed effect".into());
                }
                super::unlink_locked_row(&retired).map_err(|error| error.to_string())?;
            }
            Err("not_found") => {}
            Err(reason) => return Err(reason.into()),
        }
        if flush_chain_before_publish(base, &path) == FlushStatus::Flushed {
            Ok(())
        } else {
            Err("retired projection cleanup durability unconfirmed".into())
        }
    }

    /// `clear_inflight_state_for_snapshot` with the lock-held reason behind its outcome.
    pub(in crate::services::discord) fn for_snapshot_with_detail(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
    ) -> (Self, SnapshotClearDetail) {
        Self::checked(provider, snapshot, None, (false, |_| true))
    }

    fn checked(
        provider: &ProviderKind,
        snapshot: &InflightTurnState,
        native: Option<NativeSnapshot<'_>>,
        policy: (bool, impl FnOnce(&InflightTurnState) -> bool),
    ) -> (Self, SnapshotClearDetail) {
        let Some(root) = native
            .as_ref()
            .map(|native| native.durable_root.join("runtime/discord_inflight"))
            .or_else(inflight_runtime_root)
        else {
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
            native,
            policy,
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
        durable_successor: false,
    }
}

/// Reads the row; a present but unreadable row is logged and reported as `row_read_failed`.
pub(super) fn read_row(
    provider: &ProviderKind,
    channel_id: u64,
    path: &std::path::Path,
) -> Result<String, &'static str> {
    read_snapshot(provider, channel_id, path, false).map(|(data, _)| data)
}

fn read_snapshot(
    provider: &ProviderKind,
    channel_id: u64,
    path: &Path,
    durable: bool,
) -> Result<(String, Option<fs::File>), &'static str> {
    use std::io::Read;

    let read = || {
        if !durable {
            return fs::read_to_string(path).map(|data| (data, None));
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let mut data = String::new();
        file.read_to_string(&mut data)?;
        Ok((data, Some(file)))
    };
    read().map_err(|error| {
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
        None,
        (false, |_| true),
    )
}

fn clear_snapshot_checked(
    root: &std::path::Path,
    provider: &ProviderKind,
    channel_id: u64,
    expected: &InflightTurnIdentity,
    expected_generation: (&str, u64),
    expected_pin: (u64, Option<&super::super::InflightEpisodePin>),
    native: Option<NativeSnapshot<'_>>,
    policy: (bool, impl FnOnce(&InflightTurnState) -> bool),
) -> (GuardedClearOutcome, SnapshotClearDetail) {
    use GuardedClearOutcome::*;
    let (receipt_committed, runtime_matches) = policy;
    let (expected_updated_at, expected_save_generation) = expected_generation;
    let (expected_finalizer_turn_id, expected_episode) = expected_pin;
    let path = inflight_state_path(root, provider, channel_id);
    let native = native.map(|native| (retiring_path(&path, native.effect), native));
    if native.is_some() && !canonical_row_directory(&path) {
        return (IoError, detail("unverified_directory", None));
    }
    let Ok(_lock) = lock_inflight_state_path(&path) else {
        return (IoError, detail("lock_failed", None));
    };
    let ((data, file), staged) = match (
        read_snapshot(provider, channel_id, &path, native.is_some()),
        native.as_ref(),
    ) {
        (Ok(data), _) => (data, false),
        (Err("not_found"), Some((retirement, _))) => {
            match read_snapshot(provider, channel_id, retirement, true) {
                Ok(data) => (data, true),
                Err(reason) => return (Missing, detail(reason, None)),
            }
        }
        (Err(reason), _) => return (Missing, detail(reason, None)),
    };
    if super::super::raw_before_start_receipt(&data) {
        return (IoError, detail("start_receipt", None));
    }
    let parsed = if native.is_some() {
        parse_inflight_state_content(&data).map_err(|_| "row_parse_failed")
    } else {
        parse_row(provider, channel_id, &data)
    };
    let state = match parsed {
        Ok(state) => state,
        Err(reason) => return (Missing, detail(reason, None)),
    };
    let observed = Some(state.save_generation);
    let report = |outcome, reason| (outcome, detail(reason, observed));
    if let Some((_, authority)) = &native {
        let (base, row) = (authority.durable_root, authority.row);
        if state.rebind_origin
            || state.provider != row.provider
            || state.channel_id != channel_id
            || [row, &state].into_iter().any(|r| {
                r.channel_id == 0
                    || r.effective_finalizer_turn_id() == 0
                    || r.born_generation == 0
                    || r.save_generation == 0
                    || r.started_at.is_empty()
                    || r.updated_at.is_empty()
                    || r.runtime_kind_unknown_on_disk
                    || matches!(r.host_locator, Some(PersistedHostLocator::Unknown(_)))
                    || [&r.turn_nonce, &r.hosted_execution_nonce]
                        .into_iter()
                        .any(|nonce| nonce.as_ref().is_none_or(|n| n.trim().is_empty()))
            })
        {
            return report(UserMsgMismatch, "unverified_identity");
        }
        if row.turn_nonce != state.turn_nonce {
            if staged {
                return report(UserMsgMismatch, "retired_projection_changed");
            }
            let order = |r: &InflightTurnState| {
                Some((
                    r.born_generation,
                    parse_started_at_unix(&r.started_at)?,
                    r.user_msg_id,
                    r.save_generation,
                ))
            };
            let pair = order(&state).zip(order(row));
            if !pair.is_some_and(|(new, old)| new > old) {
                return report(UserMsgMismatch, "unproven_successor");
            }
            if !file.as_ref().is_some_and(|f| f.sync_all().is_ok())
                || flush_chain_before_publish(base, &path) != FlushStatus::Flushed
            {
                return report(IoError, "successor_sync_failed");
            }
            let mut proof = detail("durable_successor", observed);
            proof.durable_successor = true;
            return (UserMsgMismatch, proof);
        }
    }
    if state.restart_mode.is_some() && !(receipt_committed && state.prior_drain_restart()) {
        return report(PlannedRestartSkipped, "planned_restart");
    }
    if state.rebind_origin {
        return report(RebindOriginSkipped, "rebind_origin");
    }
    let mismatch = if !runtime_matches(&state)
        || native.as_ref().is_some_and(|(_, n)| {
            n.row
                .hosted_execution_nonce
                .as_deref()
                .is_none_or(str::is_empty)
                || n.row.hosted_execution_nonce != state.hosted_execution_nonce
                || n.row.session_key != state.session_key
                || n.row.hosted_record_id != state.hosted_record_id
                || n.row.host_locator != state.host_locator
                || !state.pending_circuit_evidence.is_empty()
        }) {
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
        return report(UserMsgMismatch, reason);
    }
    if native
        .as_ref()
        .is_some_and(|(_, native)| !exact_retirement_row(native.row, &state))
    {
        return report(UserMsgMismatch, "retired_projection_changed");
    }
    if !staged {
        log_inflight_remove(
            provider,
            channel_id,
            state.user_msg_id,
            "clear_inflight_state_if_matches_identity_generation",
            &path,
        );
    }
    if let Some((retirement, native)) = native {
        if !file.as_ref().is_some_and(|file| file.sync_all().is_ok()) {
            return report(IoError, "projection_sync_failed");
        }
        if !staged
            && (!matches!(fs::symlink_metadata(&retirement), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
                || super::rename_locked_row(&path, &retirement).is_err())
        {
            return report(IoError, "projection_move_failed");
        }
        if flush_chain_before_publish(native.durable_root, &path) != FlushStatus::Flushed {
            return report(IoError, "projection_sync_failed");
        }
        #[cfg(unix)]
        super::super::row_removed::removed(&path, Some(InflightEpisodePin::from_state(&state)));
        return report(Cleared, "cleared");
    }
    match super::remove_row(&path) {
        Ok(Cleared) => report(Cleared, "cleared"),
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
            report(IoError, "remove_failed")
        }
    }
}
