//! Boot consumes only complete, digest-checked native copies from the existing custody tree.
use super::*;
use crate::services::tui_input::human_frame::history::v2::native::RestoredRecord;

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn persist_native_boot_record(
    root: &Path,
    record: &RestoredRecord,
) -> Result<(), String> {
    let provider = ProviderKind::Claude;
    let ticket = &record.settlement.ticket;
    let message = ticket
        .owning_episode
        .as_ref()
        .map(|e| e.user_message_id)
        .or_else(|| ticket.key["identity"]["primary"].as_u64())
        .ok_or("native custody identity missing")?;
    let custody = root.join("discord_custody/claude");
    let _lock = super::super::custody_notice::retention::lock(&custody, true)
        .map_err(|error| error.to_string())?;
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
}

pub(in crate::services::discord) fn native_activation_custody<E: From<String>>(
    base: &Path,
    provider: &ProviderKind,
    confirm: impl Fn(&Path) -> Result<(), E>,
) -> Result<Vec<RestoredRecord>, E> {
    let custody = base.join("runtime/discord_custody").join(provider.as_str());
    for parent in custody.ancestors().take_while(|dir| *dir != base) {
        match fs::symlink_metadata(parent) {
            Ok(metadata) if !metadata.is_dir() => {
                return Err("native custody root escaped its owner".to_string().into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string().into()),
        }
    }
    match custody.canonicalize() {
        Ok(actual) if actual == custody => {}
        Ok(_) => return Err("native custody root escaped its owner".to_string().into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string().into()),
    }
    read_native_custody(&custody, provider, confirm)
}

fn read_native_custody<E: From<String>>(
    custody: &Path,
    provider: &ProviderKind,
    confirm: impl Fn(&Path) -> Result<(), E>,
) -> Result<Vec<RestoredRecord>, E> {
    let mut records = Vec::new();
    for episode in fs::read_dir(custody).map_err(|e| e.to_string())? {
        let episode = episode.map_err(|e| e.to_string())?;
        if episode.file_name() == ".DS_Store"
            && episode.file_type().map_err(|e| e.to_string())?.is_file()
        {
            continue;
        }
        if !episode.file_type().map_err(|e| e.to_string())?.is_dir() {
            return Err("native custody episode is not a directory"
                .to_string()
                .into());
        }
        let mut revisions: Vec<_> = fs::read_dir(episode.path())
            .and_then(Iterator::collect)
            .map_err(|e| e.to_string())?;
        revisions.sort_by_key(|entry| entry.file_name());
        for revision in revisions {
            if !revision.file_name().to_string_lossy().starts_with("rev-") {
                continue;
            }
            if !revision.file_type().map_err(|e| e.to_string())?.is_dir() {
                return Err("native custody revision is not a directory"
                    .to_string()
                    .into());
            }
            let manifest = revision.path().join("manifest.json");
            if fs::symlink_metadata(&manifest)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                let files: Vec<_> = fs::read_dir(revision.path())
                    .and_then(Iterator::collect)
                    .map_err(|e| e.to_string())?;
                if files.iter().any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .ends_with("-native_input.json")
                }) {
                    return Err("native custody manifest missing".to_string().into());
                }
                continue;
            }
            if !fs::symlink_metadata(&manifest)
                .map_err(|e| e.to_string())?
                .is_file()
            {
                return Err("native custody manifest is not a file".to_string().into());
            }
            let value: Value =
                serde_json::from_slice(&fs::read(&manifest).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let entries = value["entries"]
                .as_array()
                .ok_or_else(|| "native custody entries missing".to_string())?;
            for entry in entries.iter().filter(|e| e["kind"] == "native_input") {
                if value["complete"] != true || !entry["error"].is_null() {
                    return Err("native custody copy incomplete".to_string().into());
                }
                let name = entry["copy"]
                    .as_str()
                    .ok_or_else(|| "native custody copy missing".to_string())?;
                if Path::new(name).components().count() != 1
                    || !name.ends_with("-native_input.json")
                {
                    return Err("native custody copy path invalid".to_string().into());
                }
                let copy = revision.path().join(name);
                if !fs::symlink_metadata(&copy)
                    .map_err(|e| e.to_string())?
                    .is_file()
                {
                    return Err("native custody copy is not a file".to_string().into());
                }
                let bytes = fs::read(&copy).map_err(|e| format!("{}: {e}", copy.display()))?;
                if entry["sha256"].as_str() != Some(sha(&bytes).as_str()) {
                    return Err("native custody digest mismatch".to_string().into());
                }
                let value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                let record = RestoredRecord::decode_for_activation(value)?;
                let ticket = &record.settlement.ticket;
                let message = ticket
                    .owning_episode
                    .as_ref()
                    .map(|e| e.user_message_id)
                    .or_else(|| ticket.key["identity"]["primary"].as_u64())
                    .ok_or_else(|| "native custody identity missing".to_string())?;
                let key = episode_key(provider, [ticket.channel_id, message], None);
                if ticket.key["attempt"]["provider"] != provider.as_str()
                    || episode.file_name().to_str()
                        != Some(sha(key.to_string().as_bytes()).as_str())
                {
                    return Err("native custody episode mismatch".to_string().into());
                }
                confirm(&copy)?;
                confirm(&manifest)?;
                records.push(record);
            }
        }
    }
    Ok(records)
}
