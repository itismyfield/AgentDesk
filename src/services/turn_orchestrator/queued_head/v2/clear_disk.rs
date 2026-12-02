//! Independently durable effects carried by a committed clear.
use super::{ClearMarker, Owner, actor, file};
use crate::services::discord::runtime_store::{
    self, AtomicWriteContext,
    durable_publish::{FlushStatus, retry_published_status},
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{PendingQueueItem, QueuePersistenceContext, remint_fence};
use poise::serenity_prelude::ChannelId;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(super) fn capture_marker(
    path: &Path,
    channel: ChannelId,
) -> Result<Option<(ClearMarker, PendingQueueItem)>, String> {
    let _lock = file::lock(path, true)?;
    read_marker(path, channel)
}

fn read_marker(
    path: &Path,
    channel: ChannelId,
) -> Result<Option<(ClearMarker, PendingQueueItem)>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Err("dispatch marker is not a regular file".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    let item: PendingQueueItem =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if item.channel_id != Some(channel.get())
        || item.message_id == 0
        || item.source_message_ids.contains(&0)
    {
        return Err("dispatch marker has an invalid identity".into());
    }
    #[cfg(unix)]
    let (device, inode) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    #[cfg(not(unix))]
    let (device, inode) = (0, 0);
    Ok(Some((
        ClearMarker {
            device,
            inode,
            digest: hex::encode(Sha256::digest(&bytes)),
            message_id: item.message_id,
            queued_generation: item.queued_generation,
        },
        item,
    )))
}

fn remove_marker(path: &Path, channel: ChannelId, expected: &ClearMarker) -> Result<bool, String> {
    let _lock = file::lock(path, true)?;
    if let Some((observed, _)) = read_marker(path, channel)? {
        if (observed.device, observed.inode) != (expected.device, expected.inode) {
            if (observed.message_id, observed.queued_generation)
                != (expected.message_id, expected.queued_generation)
            {
                return Ok(false);
            }
            return Err("dispatch marker identity changed without a new input".into());
        }
        if &observed != expected {
            return Err("dispatch marker changed in place".into());
        }
        fs::remove_file(path).map_err(|error| error.to_string())?;
    }
    match retry_published_status(
        path,
        AtomicWriteContext::new("discord_pending_dispatch").channel_id(channel.get()),
    ) {
        FlushStatus::Flushed if read_marker(path, channel)?.is_none() => Ok(true),
        FlushStatus::Flushed => Err("dispatch marker reappeared during clear".into()),
        FlushStatus::SyncFailed { error, .. } => Err(error),
        FlushStatus::UnflushedPlatform => Err("dispatch marker directory flush unsupported".into()),
    }
}

pub(super) fn finish(
    owner: &mut Owner,
    channel: ChannelId,
    fence: &remint_fence::FenceCell,
) -> Result<(), (&'static str, String)> {
    let Some(work) = owner.snapshot.clear_postprocess.as_ref() else {
        return Ok(());
    };
    if work.checkpoint.is_some_and(|goal| {
        !crate::services::tui_input::input_key::is_real_discord_message_id_value(goal)
    }) {
        return Err((
            "queue_postprocess",
            "clear checkpoint is not a Discord message id".into(),
        ));
    }
    let (provider, token) = owner
        .snapshot
        .namespace
        .as_deref()
        .and_then(|namespace| namespace.split_once('/'))
        .and_then(|(provider, token)| Some((ProviderKind::from_str(provider)?, token)))
        .ok_or(("queue_postprocess", "clear namespace unavailable".into()))?;
    let persistence = QueuePersistenceContext::new(&provider, token, None);
    let address =
        actor::v2_queue(&persistence, channel).map_err(|error| ("queue_postprocess", error))?;
    if address.0 != owner.path || owner.snapshot.namespace.as_deref() != Some(address.1.as_str()) {
        return Err(("queue_postprocess", "clear queue address changed".into()));
    }
    let queue_lock = file::lock(&address.0, false).map_err(|error| ("queue_postprocess", error))?;
    owner
        .require_current_under_lock(&queue_lock)
        .map_err(|error| ("queue_postprocess", error))?;
    if let Some(marker) = &work.marker {
        if remove_marker(&owner.path.with_extension("dispatch"), channel, marker)
            .map_err(|error| ("marker_unlink", error))?
        {
            fence.trust_marker(&remint_fence::namespace(&persistence));
        }
    }
    if let Some(goal) = work.checkpoint {
        runtime_store::confirm_last_message_id(provider.as_str(), channel.get(), goal)
            .map_err(|error| ("last_message_checkpoint", error))?;
        runtime_store::catch_up_progress::confirm_explicit_discard(&provider, channel, goal)
            .map_err(|error| ("catch_up_checkpoint", error))?;
    }
    let mut acknowledged = owner.snapshot.clone();
    if acknowledged
        .clear_postprocess
        .as_ref()
        .is_some_and(|current| current.nonce == work.nonce)
    {
        acknowledged.clear_postprocess = None;
    }
    let prepared = owner
        .prepare(acknowledged)
        .map_err(|error| ("queue_postprocess", error))?;
    owner
        .commit_under_lock(&queue_lock, prepared)
        .map_err(|error| ("queue_postprocess", error))?;
    Ok(())
}
