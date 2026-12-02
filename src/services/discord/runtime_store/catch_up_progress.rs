//! Discord scan retirement, independent of intake checkpoints and turn completion.

use std::{fs, path::PathBuf};

use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};

use crate::services::discord::runtime_store;
use crate::services::discord::runtime_store::checkpoint_lock::CheckpointLock;
use crate::services::provider::ProviderKind;
use crate::services::tui_input::input_key::is_discord_key;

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

fn path(provider: &ProviderKind, channel: ChannelId) -> Option<PathBuf> {
    runtime_store::last_message_root().map(|root| {
        root.join(provider.as_str())
            .join(format!("{channel}.sweep.json"))
    })
}

pub fn read(provider: &ProviderKind, channel: ChannelId) -> Option<u64> {
    read_at(&path(provider, channel)?, provider, channel)
}

pub fn has_file(provider: &ProviderKind, channel: ChannelId) -> bool {
    path(provider, channel).is_some_and(|path| path.is_file())
}

fn read_at(path: &std::path::Path, provider: &ProviderKind, channel: ChannelId) -> Option<u64> {
    read_checked(path, provider, channel).ok().flatten()
}

fn read_checked(
    path: &std::path::Path,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<Option<u64>, String> {
    let Some(bytes) = runtime_store::read_checkpoint(path)? else {
        return Ok(None);
    };
    let progress: Progress = serde_json::from_str(&bytes).map_err(|error| error.to_string())?;
    if progress.version != 1
        || progress.provider != provider.as_str()
        || progress.channel_id != channel.get()
        || !is_discord_key(progress.after)
    {
        return Err("invalid scan checkpoint".into());
    }
    Ok(Some(progress.after))
}

fn encode(
    provider: &ProviderKind,
    channel: ChannelId,
    after: u64,
    origin: Origin,
) -> Result<String, String> {
    serde_json::to_string(&Progress {
        version: 1,
        provider: provider.as_str().to_string(),
        channel_id: channel.get(),
        after,
        origin,
    })
    .map_err(|error| error.to_string())
}

pub fn advance(provider: &ProviderKind, channel: ChannelId, after: u64, origin: Origin) {
    if !is_discord_key(after) {
        return;
    }
    let Some(path) = path(provider, channel) else {
        return;
    };
    let result = (|| -> Result<(), String> {
        // Lock the whole read/merge/publish so an older scan cannot undo a clear.
        let guard = CheckpointLock::acquire(&path.with_extension("json.lock"), true)
            .map_err(|error| error.to_string())?;
        if read_at(&path, provider, channel).is_some_and(|prior| prior >= after) {
            return Ok(());
        }
        let data = encode(provider, channel, after, origin)?;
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

pub fn confirm_explicit_discard(
    provider: &ProviderKind,
    channel: ChannelId,
    after: u64,
) -> Result<(), String> {
    let path = path(provider, channel).ok_or("scan progress root unavailable")?;
    let _guard = CheckpointLock::acquire(&path.with_extension("json.lock"), true)
        .map_err(|error| error.to_string())?;
    let context = runtime_store::AtomicWriteContext::new("catch_up_scan_progress")
        .provider(provider.as_str())
        .channel_id(channel.get());
    if read_checked(&path, provider, channel)?.is_none_or(|previous| previous < after) {
        let data = encode(provider, channel, after, Origin::ExplicitDiscard)?;
        let status =
            runtime_store::durable_publish::critical_publish_status(&path, &data, context)?;
        runtime_store::require_flush(status)?;
    } else {
        runtime_store::confirm_checkpoint(&path, context)?;
    }
    read_checked(&path, provider, channel)?
        .filter(|checkpoint| *checkpoint >= after)
        .ok_or_else(|| "scan progress changed during clear".to_string())?;
    Ok(())
}

pub fn remove(provider: &ProviderKind, channel: ChannelId) {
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
