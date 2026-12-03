//! Boot consumes only complete, digest-checked native copies from the existing custody tree.
use super::*;
use crate::services::tui_input::human_frame::history::v2::native::{self, RestoredRecord};
use crate::services::tui_input::human_frame::history::v2::native_delivery;

pub(in crate::services::discord) fn persist_native_boot_record(
    root: &Path,
    record: &RestoredRecord,
) -> Result<(), String> {
    persist_record(root, record, true)
}

/// Writes inline while the custody lock is free; otherwise waits for it on the blocking pool,
/// because the boot custody notice holds that lock across PG awaits on this same runtime.
pub(in crate::services::discord) async fn persist_native_boot_record_off_worker(
    root: PathBuf,
    record: RestoredRecord,
) -> Result<(), String> {
    let written =
        persist_locked(
            &root,
            &record,
            |custody| match super::super::custody_notice::retention::lock(custody, false) {
                Ok(lock) => Ok(Some(lock)),
                Err(error) if lock_busy(&error) => Ok(None),
                Err(error) => Err(error),
            },
        )?;
    if written {
        return Ok(());
    }
    tokio::task::spawn_blocking(move || persist_native_boot_record(&root, &record))
        .await
        .map_err(|error| error.to_string())?
}

fn lock_busy(error: &std::io::Error) -> bool {
    error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<fs::TryLockError>())
        .is_some_and(|inner| matches!(inner, fs::TryLockError::WouldBlock))
}

fn persist_record(root: &Path, record: &RestoredRecord, blocking: bool) -> Result<(), String> {
    persist_locked(root, record, |custody| {
        super::super::custody_notice::retention::lock(custody, blocking).map(Some)
    })
    .map(|_| ())
}

/// False, with nothing written, when `lock` reports the custody lock held elsewhere.
fn persist_locked(
    root: &Path,
    record: &RestoredRecord,
    lock: impl FnOnce(&Path) -> std::io::Result<Option<fs::File>>,
) -> Result<bool, String> {
    let provider = ProviderKind::Claude;
    let ticket = &record.settlement.ticket;
    let message = ticket
        .owning_episode
        .as_ref()
        .map(|e| e.user_message_id)
        .or_else(|| ticket.key["identity"]["primary"].as_u64())
        .ok_or("native custody identity missing")?;
    let custody = root.join("discord_custody/claude");
    let Some(_lock) = lock(&custody).map_err(|e| e.to_string())? else {
        return Ok(false);
    };
    let key = episode_key(&provider, [ticket.channel_id, message], None);
    let dir = custody.join(sha(key.to_string().as_bytes()));
    preserve_episode(
        root,
        &dir,
        key,
        vec![Item(
            "native_input",
            root.join("injected_frames.json"),
            serde_json::to_vec(record).map_err(|e| e.to_string()),
            None,
            None,
        )],
        runtime_store::process_generation_binding().generation,
        Preservation::InProcess,
    )
    .map(|()| true)
}

pub(in crate::services::discord) fn preserve_native_before_discard(
    path: &Path,
) -> Result<(), String> {
    if path
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        != Some("claude")
    {
        return Ok(());
    }
    let root = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or("native discard root missing")?;
    let channel = path
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or("native discard channel missing")?;
    let frames = root.join("injected_frames.json");
    for value in native_delivery::boot_custody_records(&frames, "claude")? {
        let record = RestoredRecord::decode(value)?;
        if record.settlement.ticket.channel_id == channel {
            persist_record(root, &record, false)?;
        }
    }
    Ok(())
}

/// Every boot record, refusing when any one of them does not decode.
#[cfg(test)]
pub(in crate::services::discord) fn native_boot_records(
    root: &Path,
    provider: &ProviderKind,
) -> Result<Vec<RestoredRecord>, String> {
    let (records, held) = native_boot_records_held(root, provider)?;
    match held.into_iter().next() {
        Some((channel, error)) => Err(format!("native boot record of {channel} refused: {error}")),
        None => Ok(records),
    }
}

/// Boot records that decode, and per channel the error of one that did not. A refused record
/// holds only its own channel; root, lock and directory faults still refuse the whole boot.
pub(in crate::services::discord) fn native_boot_records_held(
    root: &Path,
    provider: &ProviderKind,
) -> Result<(Vec<RestoredRecord>, BTreeMap<u64, String>), String> {
    let mut held = BTreeMap::new();
    let mut records = Vec::new();
    for value in native::boot_records(&root.join("injected_frames.json"), provider.as_str())? {
        let channel = value["settlement"]["ticket"]["channel_id"].as_u64();
        match (RestoredRecord::decode(value), channel) {
            (Ok(record), _) => records.push(record),
            (Err(error), Some(channel)) => drop(held.insert(channel, error)),
            (Err(error), None) => return Err(error),
        }
    }
    let custody = root.join("discord_custody").join(provider.as_str());
    let _lock =
        super::super::custody_notice::retention::lock(&custody, true).map_err(|e| e.to_string())?;
    for episode in fs::read_dir(&custody).map_err(|e| e.to_string())? {
        let episode = episode.map_err(|e| e.to_string())?;
        if !episode.file_type().map_err(|e| e.to_string())?.is_dir() {
            return Err("native custody episode is not a directory".into());
        }
        let mut revisions = fs::read_dir(episode.path())
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        revisions.sort_by_key(|entry| entry.file_name());
        for revision in revisions {
            if !revision.file_name().to_string_lossy().starts_with("rev-") {
                continue;
            }
            if !revision.file_type().map_err(|e| e.to_string())?.is_dir() {
                return Err("native custody revision is not a directory".into());
            }
            let manifest = revision.path().join("manifest.json");
            if !manifest.exists() {
                let files = fs::read_dir(revision.path())
                    .map_err(|e| e.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                if files.iter().any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .ends_with("-native_input.json")
                }) {
                    return Err("native custody manifest missing".into());
                }
                continue;
            }
            if !fs::symlink_metadata(&manifest)
                .map_err(|e| e.to_string())?
                .is_file()
            {
                return Err("native custody manifest is not a file".into());
            }
            let value: Value =
                serde_json::from_slice(&fs::read(manifest).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let entries = value["entries"]
                .as_array()
                .ok_or("native custody entries missing")?;
            for entry in entries.iter().filter(|e| e["kind"] == "native_input") {
                if value["complete"] != true || !entry["error"].is_null() {
                    return Err("native custody copy incomplete".into());
                }
                let name = entry["copy"]
                    .as_str()
                    .ok_or("native custody copy missing")?;
                if Path::new(name).components().count() != 1
                    || !name.ends_with("-native_input.json")
                {
                    return Err("native custody copy path invalid".into());
                }
                let copy = revision.path().join(name);
                if !fs::symlink_metadata(&copy)
                    .map_err(|e| e.to_string())?
                    .is_file()
                {
                    return Err("native custody copy is not a file".into());
                }
                let bytes = fs::read(copy).map_err(|e| e.to_string())?;
                if entry["sha256"].as_str() != Some(sha(&bytes).as_str()) {
                    return Err("native custody digest mismatch".into());
                }
                let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                let record = match RestoredRecord::decode(value.clone()) {
                    Ok(record) => record,
                    Err(error) => {
                        let channel = held_channel(&value, provider, &episode.file_name())?;
                        held.insert(channel, error);
                        continue;
                    }
                };
                let ticket = &record.settlement.ticket;
                let message = ticket
                    .owning_episode
                    .as_ref()
                    .map(|e| e.user_message_id)
                    .or_else(|| ticket.key["identity"]["primary"].as_u64())
                    .ok_or("native custody identity missing")?;
                let key = episode_key(provider, [ticket.channel_id, message], None);
                if ticket.key["attempt"]["provider"] != provider.as_str()
                    || episode.file_name().to_str()
                        != Some(sha(key.to_string().as_bytes()).as_str())
                {
                    return Err("native custody episode mismatch".into());
                }
                records.push(record);
            }
        }
    }
    Ok((records, held))
}

/// The channel a refused custody copy names, only when its episode directory is that channel's.
fn held_channel(
    value: &Value,
    provider: &ProviderKind,
    episode: &std::ffi::OsStr,
) -> Result<u64, String> {
    let ticket = &value["settlement"]["ticket"];
    let message = ticket["owning_episode"]["user_message_id"]
        .as_u64()
        .or_else(|| ticket["key"]["identity"]["primary"].as_u64());
    let (Some(channel), Some(message)) = (ticket["channel_id"].as_u64(), message) else {
        return Err("native custody identity missing".into());
    };
    let key = episode_key(provider, [channel, message], None);
    if episode.to_str() != Some(sha(key.to_string().as_bytes()).as_str()) {
        return Err("native custody episode mismatch".into());
    }
    Ok(channel)
}
