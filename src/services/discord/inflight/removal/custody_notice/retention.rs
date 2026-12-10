//! Expired custody is archived as a directory under the provider lock.

use super::Notice;
use crate::services::discord::{ProviderKind, inflight, tui_direct_pending_start};
use crate::services::maintenance::runtime_retention;
use crate::services::message_outbox::dedupe_key_for_message;
use serde_json::Value;
use sqlx::PgPool;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::SystemTime;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(in super::super) static OWNER_HANDOFF: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
fn between_owner_probes() {
    if let Some(handoff) = OWNER_HANDOFF.with(|slot| slot.take()) {
        handoff();
    }
}

/// A stable sidecar serializes boot preservation and retirement without moving the lock inode.
pub fn lock(custody: &Path, blocking: bool) -> io::Result<File> {
    let parent = custody.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    directory(parent)?;
    match fs::create_dir(custody) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    directory(custody)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(custody.with_extension("lock"))?;
    if blocking {
        file.lock()?;
    } else {
        file.try_lock().map_err(io::Error::other)?;
    }
    Ok(file)
}

fn directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidInput.into())
    }
}

/// Only the exact persistent notice's sent row proves delivery.
pub(super) async fn terminal(pool: &PgPool, notice: &Notice) -> Result<bool, sqlx::Error> {
    let key = dedupe_key_for_message(
        &notice.target,
        &notice.text,
        Some("boot_custody.notice"),
        Some(&notice.session),
    );
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM message_outbox
         WHERE dedupe_key = $1 AND status = 'sent' AND source = 'boot_custody_notice'
           AND target = $2 AND session_key = $3 AND reason_code = 'boot_custody.notice')",
    )
    .bind(key)
    .bind(&notice.target)
    .bind(&notice.session)
    .fetch_one(pool)
    .await
}

pub(super) fn skip_expired(
    dir: &Path,
    provider: &ProviderKind,
    episode: &Value,
    now: SystemTime,
) -> bool {
    match archive_expired(dir, now, || !live_episode(provider, episode)) {
        Ok(archived) => archived,
        Err(error) => {
            tracing::warn!(dir = %dir.display(), %error, "custody retention failed");
            true
        }
    }
}

fn live_episode(provider: &ProviderKind, episode: &Value) -> bool {
    let Some(channel) = episode["channel_id"].as_u64().filter(|id| *id != 0) else {
        return true;
    };
    let anchor = episode["anchor_id"].as_u64();
    // The worker saves inflight before removing pending-start.
    let pending = tui_direct_pending_start::holds_for_retention(provider, channel, anchor);
    #[cfg(any(test, feature = "test-support"))]
    between_owner_probes();
    if !matches!(pending, Ok(false)) {
        return true;
    }
    match inflight::load_inflight_state_read_only_result(provider, channel) {
        Err(_) => true,
        Ok(Some(row)) => {
            let same_episode = super::super::boot_custody::row_episode_key(provider, &row);
            same_episode == *episode
                || anchor.is_none_or(|anchor| anchor == row.user_msg_id && anchor == 0)
                || (anchor == Some(row.user_msg_id) && episode["anchorless"].is_null())
        }
        Ok(None) => false,
    }
}

// The provider lock keeps boot preservation serialized with archiving.
pub(in super::super) fn archive_expired(
    dir: &Path,
    now: SystemTime,
    inactive: impl FnOnce() -> bool,
) -> io::Result<bool> {
    let Some(cutoff) = runtime_retention::cutoff(now) else {
        return Ok(false);
    };
    directory(dir)?;
    let Some(modified) = old_tree_modified(dir, cutoff)? else {
        return Ok(false);
    };
    if !inactive() {
        return Ok(false);
    }
    runtime_retention::archive(
        dir,
        now.duration_since(modified).map_err(io::Error::other)?,
        "custody_expired",
    )?;
    Ok(true)
}

fn old_tree_modified(path: &Path, cutoff: SystemTime) -> io::Result<Option<SystemTime>> {
    let meta = fs::symlink_metadata(path)?;
    let mut modified = meta.modified()?;
    if modified >= cutoff {
        return Ok(None);
    }
    if meta.is_file() || meta.is_symlink() {
        return Ok(Some(modified));
    }
    if !meta.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    for entry in fs::read_dir(path)? {
        let Some(child) = old_tree_modified(&entry?.path(), cutoff)? else {
            return Ok(None);
        };
        modified = modified.max(child);
    }
    Ok(Some(modified))
}
