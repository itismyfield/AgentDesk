//! Confirmed Claude pane ends. A `!clear` can prove an existing writer's next hop.
//! Launch absence records live separately and are read for first adoption.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::durable;
use super::{ChannelStore, OStore, STORE_DIR_NAME};
use crate::services::tui_o::shadow::SourceId;

pub(crate) const DIR_NAME: &str = "o_clear_ends";
const ABSENT_DIR: &str = "o_claude_launch_ends";
pub(crate) const LAUNCH_ABSENCE: &str = "confirmed_tmux_absence";
/// Records kept per channel; an older one only proves a hop O has not applied yet.
pub(crate) const MAX_RECORDS: usize = 16;
const MAX_BYTES: u64 = 16 << 10;
const SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearEnd {
    pub channel: u64,
    pub provider: String,
    pub tmux_session: String,
    /// The execution whose end was confirmed.
    pub execution_nonce: String,
    /// The pane's source that execution was writing.
    pub source: SourceId,
    /// The channel's last binding seq when the pane was checked.
    pub binding_seq: u64,
    pub host: Option<String>,
    pub ended_at: DateTime<Utc>,
    pub basis: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Records<T> {
    schema: u32,
    records: T,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum LaunchEnd {
    Pending { end: ClearEnd, process: PaneProcess },
    Confirmed(ClearEnd),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PaneProcess {
    pub pid: u32,
    pub group: u32,
    pub starttime: Option<u64>,
    pub macos_lstart_hash: Option<u64>,
}

#[cfg(unix)]
impl PaneProcess {
    pub(crate) fn gone(&self) -> bool {
        use crate::services::process::{
            ProcessGroupProbe, ProcessIdentity, ProcessIdentityProbe, process_group_probe,
        };

        let valid = |id| (2..=i32::MAX as u32).contains(&id);
        valid(self.pid)
            && valid(self.group)
            && ProcessIdentity::from_persisted(
                self.starttime.map(u128::from),
                self.macos_lstart_hash.map(u128::from),
            )
            .probe(self.pid)
                == ProcessIdentityProbe::GoneOrReused
            && process_group_probe(self.group) == ProcessGroupProbe::Gone
    }
}

/// How an append left the record: durable, or published by its rename but with its directory
/// entry unsynced, so a host crash may still lose it.
#[derive(Debug, PartialEq, Eq)]
pub enum Appended {
    Durable,
    PublishedUnsynced(String),
}

static WRITE: Mutex<()> = Mutex::new(());
static VERSIONS: LazyLock<Mutex<HashMap<u64, watch::Sender<u64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn path(dir: &Path, channel: u64) -> PathBuf {
    dir.join(format!("{channel}.json"))
}

fn version_sender(channel: u64) -> watch::Sender<u64> {
    let mut versions = VERSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    versions
        .entry(channel)
        .or_insert_with(|| watch::channel(0).0)
        .clone()
}

/// Bumped after each append that published a record of `channel`.
pub(crate) fn subscribe(channel: u64) -> watch::Receiver<u64> {
    version_sender(channel).subscribe()
}

/// The channel's records, oldest first; a missing file has none.
pub fn read(runtime_root: &Path, channel: u64) -> Result<Vec<ClearEnd>, String> {
    read_in(&runtime_root.join(DIR_NAME), channel)
}

fn read_in<T: serde::de::DeserializeOwned>(dir: &Path, channel: u64) -> Result<Vec<T>, String> {
    let file = match fs::File::open(path(dir, channel)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("clear ends exceed their size limit".into());
    }
    let records: Records<Vec<T>> =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if records.schema != SCHEMA {
        return Err(format!("clear ends schema {}", records.schema));
    }
    Ok(records.records)
}

/// Adds `record`, dropping the oldest past `MAX_RECORDS`; an error means nothing was published.
pub fn append(runtime_root: &Path, record: ClearEnd) -> Result<Appended, String> {
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = runtime_root.join(DIR_NAME);
    let channel = record.channel;
    let appended = append_in(&dir, channel, record)?;
    version_sender(channel).send_modify(|version| *version += 1);
    super::wake::wake(channel);
    Ok(appended)
}

#[cfg(unix)]
pub(crate) fn append_launch_absence(
    runtime_root: &Path,
    record: ClearEnd,
    process: Option<PaneProcess>,
) -> Result<Appended, String> {
    let dir = runtime_root.join(ABSENT_DIR);
    let channel = record.channel;
    let _lock = launch_lock(&dir)?;
    let mut records: Vec<LaunchEnd> = read_in(&dir, channel)?;
    if records.iter().any(|entry| {
        matches!(entry, LaunchEnd::Pending { end, .. }
            if end.execution_nonce == record.execution_nonce && end.tmux_session == record.tmux_session)
    }) {
        // A later tmux absence probe cannot bypass the process check already owed.
        return Ok(Appended::Durable);
    }
    let entry = match process {
        Some(process) => LaunchEnd::Pending {
            end: record,
            process,
        },
        None => LaunchEnd::Confirmed(record),
    };
    push_bounded(&mut records, entry);
    write_in(&dir, channel, &records)
}

#[cfg(unix)]
fn launch_lock(dir: &Path) -> Result<durable::LockedFile, String> {
    durable::ensure_dir(dir).map_err(|error| error.to_string())?;
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("records.lock"))
        .map_err(|error| error.to_string())?;
    durable::LockedFile::lock(file).map_err(|error| error.to_string())
}

fn append_in(dir: &Path, channel: u64, record: ClearEnd) -> Result<Appended, String> {
    durable::ensure_dir(dir).map_err(|error| error.to_string())?;
    let mut records = read_in(dir, channel).unwrap_or_default();
    push_bounded(&mut records, record);
    write_in(dir, channel, &records)
}

fn push_bounded<T>(records: &mut Vec<T>, record: T) {
    records.push(record);
    let excess = records.len().saturating_sub(MAX_RECORDS);
    records.drain(..excess);
}

fn write_in<T: Serialize>(dir: &Path, channel: u64, records: &[T]) -> Result<Appended, String> {
    let target = path(dir, channel);
    durable::sweep_tmp(dir).map_err(|error| error.to_string())?;
    let schema = SCHEMA;
    let bytes = serde_json::to_vec(&Records { schema, records }).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("clear ends exceed their size limit".into());
    }
    let appended = match durable::replace(&target, &bytes) {
        Ok(()) => Appended::Durable,
        // The rename may have published the file before the failure; what it holds decides.
        Err(error) if fs::read(&target).is_ok_and(|now| now == bytes) => {
            Appended::PublishedUnsynced(error.to_string())
        }
        Err(error) => return Err(error.to_string()),
    };
    Ok(appended)
}

#[cfg(unix)]
pub(crate) fn confirm_pending_before_launch(
    root: &Path,
    channel: u64,
    tmux: &str,
    host: Option<&str>,
    binding_fence: impl Fn(&ClearEnd) -> Option<u64>,
) -> Result<(), String> {
    let dir = root.join(ABSENT_DIR);
    let eligible = |end: &ClearEnd| end.tmux_session == tmux && end.host.as_deref() == host;
    let observed: Vec<LaunchEnd> = read_in(&dir, channel)?;
    if !observed
        .iter()
        .any(|entry| matches!(entry, LaunchEnd::Pending { end, .. } if eligible(end)))
    {
        return Ok(());
    }
    let _lock = launch_lock(&dir)?;
    let mut records: Vec<LaunchEnd> = read_in(&dir, channel)?;
    let mut changed = false;
    for entry in &mut records {
        if let LaunchEnd::Pending { end, process } = entry
            && eligible(end)
            && process.gone()
            && let Some(binding_seq) = binding_fence(end)
            && binding_seq >= end.binding_seq
        {
            end.binding_seq = binding_seq;
            end.ended_at = Utc::now();
            *entry = LaunchEnd::Confirmed(end.clone());
            changed = true;
        }
    }
    if changed {
        write_in(&dir, channel, &records)?;
    }
    Ok(())
}

impl OStore {
    pub(crate) fn first_claude_ends(&self, channel: u64) -> Result<Vec<ClearEnd>, String> {
        let root = self.root.parent().ok_or("the store has no runtime root")?;
        let mut records = read(root, channel)?;
        records.retain(|end| end.basis == "confirmed_clear");
        let dir = root.join(ABSENT_DIR);
        let launch_ends: Vec<LaunchEnd> = read_in(&dir, channel)?;
        records.extend(launch_ends.into_iter().filter_map(|entry| match entry {
            LaunchEnd::Confirmed(end) if end.basis == LAUNCH_ABSENCE => Some(end),
            _ => None,
        }));
        Ok(records)
    }
}

#[cfg(test)]
#[path = "clear_end_tests.rs"]
mod tests;

impl ChannelStore {
    /// The clear ends of this channel, read beside the store under the same runtime root.
    pub(crate) fn clear_ends(&self) -> Result<Vec<ClearEnd>, String> {
        let root = (self.dir.parent())
            .filter(|parent| {
                parent
                    .file_name()
                    .is_some_and(|name| name == STORE_DIR_NAME)
            })
            .and_then(Path::parent)
            .ok_or("the store has no runtime root")?;
        read(root, self.init.channel)
    }
}
