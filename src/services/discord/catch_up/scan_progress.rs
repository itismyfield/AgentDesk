use std::{fs, path::PathBuf};

use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};

use super::super::{is_synthetic_headless_message_id_raw, runtime_store};
use crate::domain::provider::ProviderKind;
use crate::services::discord::runtime_store::checkpoint_lock::CheckpointLock;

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

pub(crate) async fn fresh_install_cutoff(
    start_ms: i64,
    pool: Option<&sqlx::PgPool>,
) -> Option<i64> {
    let root = runtime_store::last_message_root()?;
    let unrelated = |e: fs::DirEntry| !e.file_name().to_string_lossy().ends_with(".sweep.json");
    let empty = |provider: &str| match fs::read_dir(root.join(provider)) {
        Ok(mut files) => files.all(|f| f.is_ok_and(unrelated)),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    let providers = crate::domain::provider::provider_catalog();
    if !providers.iter().all(|p| empty(p.id)) {
        return None;
    }
    let empty_history = match pool {
        Some(pool) => crate::db::turns::history_is_empty(pool).await.ok()?,
        None => true,
    };
    empty_history.then_some(start_ms)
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
