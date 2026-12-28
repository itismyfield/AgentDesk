use std::{fs, path::PathBuf};

use serde::{Deserialize, Serialize};

use super::super::reaction_lifecycle::is_real_discord_message_id_value;
use super::super::{
    SharedData, advance_last_message_checkpoint, is_synthetic_headless_message_id_raw,
    mailbox_clear_channel, runtime_store,
};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::platform::checkpoint_lock::CheckpointLock;
use crate::services::turn_orchestrator::ClearChannelResult;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Origin {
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

fn path(provider: &ProviderKind, channel: ChannelId) -> Option<PathBuf> {
    runtime_store::last_message_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel}.sweep.json"))
    })
}

pub(super) fn read(provider: &ProviderKind, channel: ChannelId) -> Option<u64> {
    read_with_origin(provider, channel).map(|(after, _)| after)
}

pub(super) fn read_with_origin(
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<(u64, Origin)> {
    read_at(&path(provider, channel)?, provider, channel)
}

pub(super) fn has_file(provider: &ProviderKind, channel: ChannelId) -> bool {
    path(provider, channel).is_some_and(|path| path.is_file())
}

fn read_at(
    path: &std::path::Path,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<(u64, Origin)> {
    let progress: Progress = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (progress.version == 1
        && progress.provider == provider.as_str()
        && progress.channel_id == channel.get()
        && progress.after > 0
        && !is_synthetic_headless_message_id_raw(progress.after))
    .then_some((progress.after, progress.origin))
}

pub(super) fn advance(provider: &ProviderKind, channel: ChannelId, after: u64, origin: Origin) {
    if after == 0 || is_synthetic_headless_message_id_raw(after) {
        return;
    }
    let Some(path) = path(provider, channel) else {
        return;
    };
    let result = (|| -> Result<(), String> {
        let guard = CheckpointLock::acquire(&path.with_extension("json.lock"), true)
            .map_err(|error| error.to_string())?;
        if read_at(&path, provider, channel).is_some_and(|(prior, _)| prior >= after) {
            return Ok(());
        }
        let progress = Progress {
            version: 1,
            provider: provider.as_str().to_string(),
            channel_id: channel.get(),
            after,
            origin,
        };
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

pub(super) fn remove(provider: &ProviderKind, channel: ChannelId) {
    let Some(path) = path(provider, channel) else {
        return;
    };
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

pub(in crate::services::discord) async fn clear_channel_discarding_catch_up_backlog(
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
        );
    }
    cleared
}

pub(in crate::services::discord) fn discard_cleared_backlog(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    discarded: impl Iterator<Item = u64>,
) {
    let mut scan = shared.catch_up_scan_in_progress.entry(channel_id);
    shared.catch_up_retry_pending.remove(&channel_id);
    if let dashmap::mapref::entry::Entry::Occupied(slot) = &mut scan {
        slot.get_mut().1 = None;
    }
    let real = |id: &u64| {
        is_real_discord_message_id_value(*id) && !is_synthetic_headless_message_id_raw(*id)
    };
    if let Some(newest) = discarded.filter(real).max() {
        advance_last_message_checkpoint(shared, provider, channel_id, MessageId::new(newest));
        advance(provider, channel_id, newest, Origin::ExplicitDiscard);
    }
    drop(scan);
}
