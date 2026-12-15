use std::collections::HashSet;
use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::process::ProcessIdentity;

pub(super) const RECORD: &str = "child.json";

#[derive(Serialize, Deserialize)]
struct Record {
    pid: u32,
    pgid: u32,
    starttime: Option<u128>,
    macos_lstart_hash: Option<u128>,
    conversation: Option<uuid::Uuid>,
}

pub(super) fn write_record(path: &Path, pid: u32) -> Result<(), String> {
    let identity = ProcessIdentity::capture(pid);
    let body = serde_json::to_string(&Record {
        pid,
        pgid: pid,
        starttime: identity.persisted_starttime(),
        macos_lstart_hash: identity.persisted_macos_lstart_hash(),
        conversation: None,
    })
    .map_err(|error| error.to_string())?;
    crate::domain::atomic_write::prepare(path, &body)
        .and_then(|prepared| prepared.publish())
        .map(drop)
        .map_err(|error| format!("{error:?}"))
}

pub(super) fn record_session(path: &Path, conversation: uuid::Uuid) -> std::io::Result<()> {
    let mut record = read_record(path)?;
    record.conversation = Some(conversation);
    let body = serde_json::to_string(&record)?;
    crate::domain::atomic_write::prepare(path, &body)
        .and_then(|prepared| prepared.publish())
        .map(drop)
        .map_err(|error| std::io::Error::other(format!("{error:?}")))
}

fn read_record(path: &Path) -> std::io::Result<Record> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
    }
    Ok(serde_json::from_reader(file.take(4097))?)
}

fn recorded_conversation(path: &Path) -> std::io::Result<Option<uuid::Uuid>> {
    let record = read_record(path)?;
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    if record.pid == 0
        || record.pgid == 0
        || record.pgid > i32::MAX as u32
        || record.pid > i32::MAX as u32
    {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use crate::services::process::{
            ProcessGroupProbe, ProcessIdentity, ProcessIdentityProbe, process_group_probe,
        };
        let identity = ProcessIdentity::from_persisted(record.starttime, record.macos_lstart_hash);
        if identity.probe(record.pid) == ProcessIdentityProbe::GoneOrReused
            && process_group_probe(record.pgid) == ProcessGroupProbe::Gone
        {
            return Ok(None);
        }
    }
    record
        .conversation
        .filter(|id| !id.is_nil())
        .map(Some)
        .ok_or_else(invalid)
}

pub(super) fn forget(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("could not remove {}: {error}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Clears a crashed predecessor before this destination's first spawn. `Err` keeps
/// the record and holds the spawn; the next input judges again.
pub(super) fn sweep_recorded(path: &Path) -> Result<(), String> {
    let body = match std::fs::read(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        Ok(body) => body,
    };
    let Ok(record) = serde_json::from_slice::<Record>(&body) else {
        tracing::warn!(path = %path.display(), "unreadable agy acp child record removed");
        return forget(path);
    };
    tracing::info!(pid = record.pid, pgid = record.pgid, starttime = ?record.starttime, lstart = ?record.macos_lstart_hash, "agy acp child record found before spawn");
    // Windows: the dcserver job closed the tree; a recorded PID cannot be verified, so no signal.
    #[cfg(unix)]
    sweep_group(&record)?;
    forget(path)
}

#[cfg(unix)]
fn sweep_group(record: &Record) -> Result<(), String> {
    use crate::services::process::{
        ProcessGroupProbe as Group, ProcessIdentityProbe as Leader, kill_pid_tree,
        kill_pid_tree_if_identity_matches, process_group_probe, unix_process_presence,
    };
    use std::time::Duration;
    let identity = ProcessIdentity::from_persisted(record.starttime, record.macos_lstart_hash);
    match identity.probe(record.pid) {
        Leader::Same => {
            kill_pid_tree_if_identity_matches(record.pid, identity);
        }
        Leader::GoneOrReused => match unix_process_presence(record.pid) {
            // A live group keeps its number from being reissued, so it is still the old child's.
            Group::Gone if process_group_probe(record.pgid) == Group::Live => {
                kill_pid_tree(record.pgid)
            }
            Group::Gone => {}
            // A reused PID means the old group had already vanished.
            Group::Live => return Ok(()),
            Group::ProbeError => return Err("could not probe the previous agy process".into()),
        },
        Leader::ProbeError => return Err("could not verify the previous agy process".into()),
    }
    crate::services::process::reaping::wait_for_group_exit(
        Duration::from_secs(2),
        Duration::from_millis(50),
        || Ok(process_group_probe(record.pgid) != Group::Gone),
    )
    .map_err(|_| "the previous agy process group is still alive".into())
}

fn optional_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).map(Some),
        Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn live_conversation_ids(runtime_root: &Path) -> io::Result<HashSet<Uuid>> {
    if optional_directory(runtime_root)?.is_none() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    let mut ids = HashSet::new();
    for entry in optional_directory(&runtime_root.join("agy_acp"))?
        .into_iter()
        .flatten()
    {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.parse::<u64>().is_ok())
        {
            continue;
        }
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        let path = entry.path().join(RECORD);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                ids.extend(recorded_conversation(&path)?);
                Ok(())
            }
            Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }?;
    }
    Ok(ids)
}
