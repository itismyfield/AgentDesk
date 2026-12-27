use crate::domain::human_input::is_discord_key;
use crate::domain::provider::ProviderKind;
use poise::serenity_prelude::{ChannelId, MessageId};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, path::PathBuf};

const DISK_CAP: usize = 2048;
const DISK_TTL_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Serialize, Deserialize)]
struct Ring {
    entries: Vec<Entry>,
}
#[derive(Serialize, Deserialize)]
struct Entry {
    channel_id: u64,
    message_id: u64,
    at_epoch_ms: i64,
    #[serde(default)]
    joined: bool,
}

fn path(provider: &ProviderKind) -> Option<PathBuf> {
    Some(
        super::last_message_root()?
            .join(provider.as_str())
            .join("dispatched_inputs.json"),
    )
}
fn load(path: &std::path::Path) -> Vec<Entry> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Ring>(&bytes) {
            Ok(ring) => ring.entries,
            Err(error) => {
                tracing::warn!(%error, "dispatch ring malformed; rescanning");
                Vec::new()
            }
        },
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error, "dispatch ring unreadable; rescanning");
            }
            Vec::new()
        }
    }
}
fn fresh(entry: &Entry, now: i64) -> bool {
    (0..DISK_TTL_MS).contains(&now.saturating_sub(entry.at_epoch_ms))
}

pub fn record(
    provider: &ProviderKind,
    channel: ChannelId,
    primary: MessageId,
    absorbed: &[MessageId],
) -> Result<(), String> {
    write(provider, channel, primary, absorbed, false)
}

pub fn record_joined(
    provider: &ProviderKind,
    channel: impl Into<ChannelId>,
    message: impl Into<MessageId>,
) -> Result<(), String> {
    write(provider, channel.into(), message.into(), &[], true)
}

fn write(
    provider: &ProviderKind,
    channel: ChannelId,
    primary: MessageId,
    absorbed: &[MessageId],
    joined: bool,
) -> Result<(), String> {
    let mut ids: HashSet<u64> = std::iter::once(primary)
        .chain(absorbed.iter().copied())
        .map(|id| id.get())
        .filter(|id| is_discord_key(*id))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    update(provider, |entries, now| {
        entries.retain(|entry| {
            if entry.joined && !joined {
                ids.remove(&entry.message_id);
                return true;
            }
            !ids.contains(&entry.message_id) || (!joined && entry.channel_id != channel.get())
        });
        entries.extend(ids.into_iter().map(|message_id| Entry {
            channel_id: channel.get(),
            message_id,
            at_epoch_ms: now,
            joined,
        }));
        let mut excess = entries
            .iter()
            .filter(|entry| entry.joined == joined)
            .count()
            .saturating_sub(DISK_CAP);
        entries.retain(|entry| {
            if excess == 0 || entry.joined != joined {
                return true;
            }
            excess -= 1;
            false
        });
        true
    })
}

pub fn return_to_queue(
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
) -> Result<(), String> {
    if !is_discord_key(message.get()) {
        return Ok(());
    }
    update(provider, |entries, _| {
        let before = entries.len();
        entries.retain(|entry| {
            !(entry.joined
                && entry.channel_id == channel.get()
                && entry.message_id == message.get())
        });
        entries.len() != before
    })
}

fn update(
    provider: &ProviderKind,
    edit: impl FnOnce(&mut Vec<Entry>, i64) -> bool,
) -> Result<(), String> {
    let path = path(provider).ok_or("runtime root unavailable")?;
    #[cfg(unix)]
    let _lock = super::record_lock::lock_record_path(&path)?;
    #[cfg(not(unix))]
    let _lock = {
        fs::create_dir_all(path.parent().ok_or("dispatch path has no parent")?)
            .map_err(|e| e.to_string())?;
        let file = super::record_lock::open_lock_sidecar(&path.with_extension("json.lock"))
            .map_err(|e| e.to_string())?;
        file.lock().map_err(|e| e.to_string())?;
        file
    };
    let now = chrono::Utc::now().timestamp_millis();
    let mut entries = load(&path);
    entries.retain(|entry| fresh(entry, now));
    if !edit(&mut entries, now) {
        return Ok(());
    }
    super::atomic_write(
        &path,
        &serde_json::to_string(&Ring { entries }).map_err(|e| e.to_string())?,
    )?;
    super::fsync_parent_dir(&path).map_err(|e| e.to_string())
}

fn live(provider: &ProviderKind) -> impl Iterator<Item = Entry> {
    let entries = path(provider).map(|path| load(&path)).unwrap_or_default();
    live_at(entries, chrono::Utc::now().timestamp_millis())
}

fn live_at(entries: Vec<Entry>, now: i64) -> impl Iterator<Item = Entry> {
    entries
        .into_iter()
        .filter(move |entry| is_discord_key(entry.message_id) && fresh(entry, now))
}

pub fn read(provider: &ProviderKind, channel: ChannelId) -> HashSet<u64> {
    live(provider)
        .filter(|entry| entry.joined || entry.channel_id == channel.get())
        .map(|entry| entry.message_id)
        .collect()
}

pub fn joined(provider: &ProviderKind, message: MessageId) -> bool {
    is_discord_key(message.get())
        && live(provider).any(|entry| entry.joined && entry.message_id == message.get())
}

#[cfg(test)]
#[path = "dispatched_tests.rs"]
mod tests;
