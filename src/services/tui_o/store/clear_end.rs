use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::durable;
use super::{ChannelStore, OStore};
use crate::services::tui_o::shadow::SourceId;

pub(crate) const DIR_NAME: &str = "o_clear_ends";
const ABSENT_DIR: &str = "o_claude_launch_ends";
pub(crate) const LAUNCH_ABSENCE: &str = "confirmed_tmux_absence";
pub(crate) const MAX_RECORDS: usize = 16;
const MAX_BYTES: u64 = 16 << 10;
const SCHEMA: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearEnd {
    pub channel: u64,
    pub provider: String,
    pub tmux_session: String,
    pub execution_nonce: String,
    pub source: SourceId,
    pub binding_seq: u64,
    pub host: Option<String>,
    pub ended_at: DateTime<Utc>,
    pub basis: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Records {
    schema: u32,
    records: Vec<ClearEnd>,
}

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

pub(crate) fn subscribe(channel: u64) -> watch::Receiver<u64> {
    version_sender(channel).subscribe()
}

pub fn read(runtime_root: &Path, channel: u64) -> Result<Vec<ClearEnd>, String> {
    read_in(&runtime_root.join(DIR_NAME), channel)
}

fn read_in(dir: &Path, channel: u64) -> Result<Vec<ClearEnd>, String> {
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
    let records: Records = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if records.schema != SCHEMA {
        return Err(format!("clear ends schema {}", records.schema));
    }
    Ok(records.records)
}

pub fn append(runtime_root: &Path, record: ClearEnd) -> Result<Appended, String> {
    append_in(&runtime_root.join(DIR_NAME), record)
}

fn append_in(dir: &Path, record: ClearEnd) -> Result<Appended, String> {
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let channel = record.channel;
    let target = path(dir, channel);
    durable::ensure_dir(dir).map_err(|error| error.to_string())?;
    durable::sweep_tmp(dir).map_err(|error| error.to_string())?;
    let mut records = read_in(dir, channel).unwrap_or_default();
    records.push(record);
    let excess = records.len().saturating_sub(MAX_RECORDS);
    records.drain(..excess);
    let schema = SCHEMA;
    let bytes = serde_json::to_vec(&Records { schema, records }).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("clear ends exceed their size limit".into());
    }
    let appended = match durable::replace(&target, &bytes) {
        Ok(()) => Appended::Durable,
        Err(error) if fs::read(&target).is_ok_and(|now| now == bytes) => {
            Appended::PublishedUnsynced(error.to_string())
        }
        Err(error) => return Err(error.to_string()),
    };
    if dir.ends_with(DIR_NAME) {
        version_sender(channel).send_modify(|version| *version += 1);
        super::wake::wake(channel);
    }
    Ok(appended)
}

impl OStore {
    pub(crate) fn first_claude_ends(&self, channel: u64) -> Result<Vec<ClearEnd>, String> {
        let root = self.root.parent().ok_or("the store has no runtime root")?;
        let mut records = read(root, channel)?;
        records.retain(|end| end.basis == "confirmed_clear");
        records.extend(
            read_in(&root.join(ABSENT_DIR), channel)?
                .into_iter()
                .filter(|end| end.basis == LAUNCH_ABSENCE),
        );
        Ok(records)
    }
}

#[cfg(test)]
#[path = "clear_end_tests.rs"]
mod tests;

impl ChannelStore {
    pub(crate) fn clear_ends(&self) -> Result<Vec<ClearEnd>, String> {
        read(self.runtime_root()?, self.init.channel)
    }
}
