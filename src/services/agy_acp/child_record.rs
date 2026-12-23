use std::collections::HashSet;
use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(super) const RECORD: &str = "child.json";

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) pid: u32,
    pub(super) pgid: u32,
    pub(super) starttime: Option<u128>,
    pub(super) macos_lstart_hash: Option<u128>,
    pub(super) conversation: Option<uuid::Uuid>,
}

pub(super) fn read_record(path: &Path) -> std::io::Result<Record> {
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

fn recorded_conversation(path: &Path, gone: &impl Fn(&Record) -> bool) -> io::Result<Option<Uuid>> {
    let record = read_record(path)?;
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    if record.pid == 0
        || record.pgid == 0
        || record.pgid > i32::MAX as u32
        || record.pid > i32::MAX as u32
    {
        return Err(invalid());
    }
    if gone(&record) {
        return Ok(None);
    }
    record
        .conversation
        .filter(|id| !id.is_nil())
        .map(Some)
        .ok_or_else(invalid)
}

fn optional_directory(path: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::read_dir(path).map(Some),
        Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn live_conversation_ids(
    runtime_root: &Path,
    gone: impl Fn(&Record) -> bool,
    channels: &mut super::retention::Channels,
) -> io::Result<HashSet<Uuid>> {
    if optional_directory(runtime_root)?.is_none() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    let mut ids = HashSet::new();
    for entry in optional_directory(&runtime_root.join("agy_acp"))?
        .into_iter()
        .flatten()
    {
        let entry = entry?;
        let Some(channel) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        if !entry.file_type()?.is_dir() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        let path = entry.path().join(RECORD);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => {
                if let Some(id) = recorded_conversation(&path, &gone)? {
                    channels.busy.insert(channel);
                    ids.insert(id);
                } else {
                    channels.exited.insert(channel);
                }
                Ok(())
            }
            Ok(_) => Err(io::Error::from(io::ErrorKind::InvalidData)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }?;
    }
    Ok(ids)
}
