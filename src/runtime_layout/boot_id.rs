//! The dcserver boot id, read from the runtime root's pid file.

use crate::domain::file_sync::fsync_parent_dir;
use std::{fs, io::Write, path::Path, time::UNIX_EPOCH};

fn boot_id_from_pid_file(pid_file: &Path) -> Result<String, String> {
    let pid = fs::read_to_string(pid_file)
        .map_err(|error| format!("read dcserver pid file {}: {error}", pid_file.display()))?
        .trim()
        .to_string();
    if pid.is_empty() {
        return Err(format!("dcserver pid file {} is empty", pid_file.display()));
    }
    let mtime = fs::metadata(pid_file)
        .and_then(|meta| meta.modified())
        .map_err(|error| {
            format!(
                "read dcserver pid file metadata {}: {error}",
                pid_file.display()
            )
        })?
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("dcserver pid file mtime before epoch: {error}"))?
        .as_secs();
    Ok(format!("{pid}-{mtime}"))
}

pub fn current_boot_id_at(root: &Path) -> Result<String, String> {
    boot_id_from_pid_file(&root.join("runtime").join("dcserver.pid"))
}

pub(crate) fn boot_file_seconds(id: &str) -> Option<i64> {
    let (pid, seconds) = id.split_once('-')?;
    (pid.parse::<u32>().ok()? > 0).then_some(i64::try_from(seconds.parse::<u64>().ok()?).ok()?)
}

pub(crate) fn observe_start(root: Option<&Path>, process_started_ms: i64) {
    if let Some(root) = root
        && let Err(error) = record_owned_start(root, process_started_ms)
    {
        tracing::warn!(%error, "startup census inventory publication failed");
    }
}

pub(crate) fn record_owned_start(root: &Path, process_started_ms: i64) -> Result<(), String> {
    let Ok(id) = current_boot_id_at(root) else {
        return Ok(());
    };
    let owner_prefix = format!("{}-", std::process::id());
    if !id.starts_with(owner_prefix.as_str())
        || boot_file_seconds(&id)
            .is_none_or(|seconds| seconds < process_started_ms.div_euclid(1000))
    {
        return Ok(());
    }
    let doctor = root.join("runtime/doctor");
    let dir = doctor.join("startup");
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{id}.boot"));
    let start = serde_json::json!({"schema_version":1,"kind":"boot_start","boot_id":id,
        "started_at":chrono::Utc::now().to_rfc3339()});
    let mut draft = tempfile::NamedTempFile::new_in(&dir).map_err(|error| error.to_string())?;
    draft
        .write_all(start.to_string().as_bytes())
        .and_then(|()| draft.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    draft
        .persist_noclobber(&path)
        .map_err(|error| error.error.to_string())?;
    for entry in [&path, &dir, &doctor] {
        fsync_parent_dir(entry).map_err(|error| error.to_string())?;
    }
    Ok(())
}
