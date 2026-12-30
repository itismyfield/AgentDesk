use std::time::Instant;

use crate::domain::ids::ChannelId;

use crate::services::turn_orchestrator::MAX_INTERVENTIONS_PER_CHANNEL;

use super::super::SharedData;

const CATCH_UP_RETRY_QUEUE_THRESHOLD: usize = MAX_INTERVENTIONS_PER_CHANNEL / 2;
pub const CATCH_UP_RETRY_FETCH_FAILURE_LIMIT: u8 = 4;
pub const CATCH_UP_RETRY_DEFERRED_REARM_LIMIT: u8 = 8;

const HOLD_TTL: std::time::Duration = std::time::Duration::from_secs(86_400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatchUpRetryState {
    pub checkpoint: u64,
    pub fetch_failures: u8,
    pub deferred_rearms: u8,
    pub armed_at: Instant,
    pub phase2_range: Option<(u64, u64)>,
}

impl CatchUpRetryState {
    pub fn is_exhausted_hold(self) -> bool {
        self.deferred_rearms > CATCH_UP_RETRY_DEFERRED_REARM_LIMIT
    }

    pub fn hold_expired_at(self, now: Instant) -> bool {
        self.is_exhausted_hold() && now.saturating_duration_since(self.armed_at) >= HOLD_TTL
    }

    pub fn new_at(checkpoint: u64, armed_at: Instant) -> Self {
        Self {
            checkpoint,
            fetch_failures: 0,
            deferred_rearms: 0,
            armed_at,
            phase2_range: None,
        }
    }

    pub fn after_fetch_failure(self) -> Option<Self> {
        let fetch_failures = self.fetch_failures.saturating_add(1);
        (fetch_failures <= CATCH_UP_RETRY_FETCH_FAILURE_LIMIT).then_some(Self {
            checkpoint: self.checkpoint,
            fetch_failures,
            deferred_rearms: self.deferred_rearms,
            armed_at: self.armed_at,
            phase2_range: self.phase2_range,
        })
    }

    pub fn after_deferred_rearm(self, checkpoint: u64) -> Option<Self> {
        let deferred_rearms = self.deferred_rearms.saturating_add(1);
        (deferred_rearms <= CATCH_UP_RETRY_DEFERRED_REARM_LIMIT).then_some(Self {
            checkpoint,
            fetch_failures: self.fetch_failures,
            deferred_rearms,
            armed_at: self.armed_at,
            phase2_range: self.phase2_range,
        })
    }
}

pub(in crate::services::chat) fn should_trigger_catch_up_retry(queue_len: usize) -> bool {
    queue_len <= CATCH_UP_RETRY_QUEUE_THRESHOLD
}

pub fn take_catch_up_retry_checkpoint_after_queue_drain(
    shared: &SharedData,
    channel_id: ChannelId,
    queue_len_after: usize,
) -> Option<CatchUpRetryState> {
    if !should_trigger_catch_up_retry(queue_len_after) {
        return None;
    }
    if !shared
        .catch_up_retry_pending
        .get(&channel_id)
        .is_some_and(|state| !state.is_exhausted_hold())
    {
        return None;
    }
    let mut slot = shared
        .catch_up_scan_in_progress
        .entry(channel_id)
        .or_insert((false, None));
    if slot.0 || slot.1.is_some() {
        return None;
    }
    let retry = shared
        .catch_up_retry_pending
        .remove_if(&channel_id, |_, state| !state.is_exhausted_hold())
        .map(|(_, state)| state);
    slot.1 = retry;
    drop(slot);
    if retry.is_none() {
        shared
            .catch_up_scan_in_progress
            .remove_if(&channel_id, |_, slot| !slot.0 && slot.1.is_none());
    }
    retry
}

#[path = "catch_up_retry/scan"]
pub mod scan {
    use std::{fs, path::PathBuf};

    use serde::{Deserialize, Serialize};

    use crate::domain::human_input::is_real_discord_message_id_value;
    use crate::domain::ids::{ChannelId, MessageId};
    use crate::domain::provider::{ProviderKind, provider_catalog};
    use crate::services::chat::{
        SharedData, advance_last_message_checkpoint, is_synthetic_headless_message_id_raw,
        mailbox_clear_channel, runtime_store,
    };
    use crate::services::platform::checkpoint_lock::CheckpointLock;
    use crate::services::turn_orchestrator::ClearChannelResult;

    #[derive(Clone, Copy, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Origin {
        ObservedFrontier,
        RecentLowerBound,
        ExplicitDiscard,
    }

    #[derive(Serialize, Deserialize)]
    struct Progress {
        version: u8,
        provider: String,
        channel_id: u64,
        after: u64,
        origin: Origin,
    }

    impl Progress {
        fn priority(&self) -> (bool, u64) {
            match self.origin {
                Origin::ObservedFrontier | Origin::ExplicitDiscard => (true, self.after),
                Origin::RecentLowerBound => (false, u64::MAX - self.after),
            }
        }
    }

    fn path(provider: &str, channel: ChannelId) -> Option<PathBuf> {
        Some(
            runtime_store::last_message_root()?
                .join(provider)
                .join(format!("{channel}.sweep.json")),
        )
    }

    fn channel_files(channel: ChannelId) -> impl Iterator<Item = (&'static str, PathBuf)> {
        provider_catalog()
            .iter()
            .filter_map(move |entry| Some((entry.id, path(entry.id, channel)?)))
    }

    fn channel_progress(channel: ChannelId) -> Option<Progress> {
        channel_files(channel)
            .filter_map(|(provider, file)| read_at(&file, provider, channel))
            .max_by_key(Progress::priority)
    }

    pub fn read(channel: ChannelId) -> Option<u64> {
        channel_progress(channel).map(|mark| mark.after)
    }

    pub fn read_with_origin(channel: ChannelId) -> Option<(u64, Origin)> {
        channel_progress(channel).map(|mark| (mark.after, mark.origin))
    }

    pub fn has_local_file(provider: &ProviderKind, channel: ChannelId) -> bool {
        path(provider.as_str(), channel).is_some_and(|path| path.is_file())
    }

    pub fn remove_deleted_channel(channel: ChannelId) {
        for (_, file) in channel_files(channel) {
            remove(file, channel);
        }
    }

    fn remove(path: PathBuf, channel: ChannelId) {
        let lock_path = path.with_extension("json.lock");
        if !path.exists() && !lock_path.exists() {
            return;
        }
        let result = (|| -> std::io::Result<()> {
            let guard = CheckpointLock::acquire(&lock_path, true)?;
            for file in [&path, &lock_path] {
                match fs::remove_file(file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
            let sync = runtime_store::fsync_parent_dir(&path);
            drop(guard);
            sync
        })();
        if let Err(error) = result {
            tracing::warn!(channel_id=channel.get(), %error, "stale scanner progress removal failed");
        }
    }

    fn read_at(path: &std::path::Path, provider: &str, channel: ChannelId) -> Option<Progress> {
        let progress: Progress = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        (progress.version == 1
            && progress.provider == provider
            && progress.channel_id == channel.get()
            && progress.after > 0
            && !is_synthetic_headless_message_id_raw(progress.after))
        .then_some(progress)
    }

    pub fn advance(provider: &ProviderKind, channel: ChannelId, after: u64, origin: Origin) {
        if after == 0 || is_synthetic_headless_message_id_raw(after) {
            return;
        }
        let progress = Progress {
            version: 1,
            provider: channel_progress(channel)
                .map_or_else(|| provider.as_str().to_owned(), |mark| mark.provider),
            channel_id: channel.get(),
            after,
            origin,
        };
        let Some(path) = path(&progress.provider, channel) else {
            return;
        };
        let result = (|| -> Result<(), String> {
            let guard = CheckpointLock::acquire(&path.with_extension("json.lock"), true)
                .map_err(|error| error.to_string())?;
            if read_at(&path, &progress.provider, channel)
                .is_some_and(|prior| prior.priority() >= progress.priority())
            {
                return Ok(());
            }
            let data = serde_json::to_string(&progress).map_err(|error| error.to_string())?;
            runtime_store::atomic_write(&path, &data)?;
            let sync = runtime_store::fsync_parent_and_ancestors(&path);
            drop(guard);
            sync.map_err(|error| error.to_string())
        })();
        if let Err(error) = result {
            tracing::warn!(channel_id = channel.get(), provider = provider.as_str(), %error,
            "catch-up scanner progress not durably published; next scan may reread inputs");
        }
    }

    pub(in crate::services::chat) async fn clear_channel_discarding_catch_up_backlog(
        shared: &SharedData,
        provider: &ProviderKind,
        channel_id: ChannelId,
    ) -> ClearChannelResult {
        let cleared = mailbox_clear_channel(shared, provider, channel_id).await;
        if cleared.persistence.failed.is_empty() && !cleared.persistence.count_unknown {
            discard_cleared_backlog(
                shared,
                provider,
                channel_id,
                cleared.discarded_message_ids.iter().map(|id| id.get()),
            )
            .await;
        }
        cleared
    }

    pub(in crate::services::chat) async fn discard_cleared_backlog(
        shared: &SharedData,
        provider: &ProviderKind,
        channel_id: ChannelId,
        discarded: impl Iterator<Item = u64>,
    ) {
        let ids: Vec<_> = discarded.collect();
        let mut scan = shared.catch_up_scan_in_progress.entry(channel_id);
        shared.catch_up_retry_pending.remove(&channel_id);
        if let dashmap::mapref::entry::Entry::Occupied(slot) = &mut scan {
            slot.get_mut().1 = None;
        }
        let real = |id: &u64| {
            is_real_discord_message_id_value(*id) && !is_synthetic_headless_message_id_raw(*id)
        };
        if let Some(newest) = ids.iter().copied().filter(real).max() {
            advance_last_message_checkpoint(shared, provider, channel_id, MessageId::new(newest));
            advance(provider, channel_id, newest, Origin::ExplicitDiscard);
        }
        drop(scan);
        if !ids.is_empty()
            && let Err(error) = adk_engine::services::turn_cancel_queue_guard::close_unstarted(
                shared.pg_pool.as_ref(),
                channel_id.get(),
                ids.into_iter(),
            )
            .await
        {
            tracing::error!(channel_id = channel_id.get(), %error, "failed to close cleared queued deliveries");
        }
    }
}
