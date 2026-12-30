use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::durable;
use super::wake::{Versions, version_sender};
use super::{ChannelStore, OStore};
use crate::services::tui_o::shadow::SourceId;

pub(crate) const DIR_NAME: &str = "o_clear_ends";
const ABSENT_DIR: &str = "o_claude_launch_ends";
pub(crate) const LAUNCH_ABSENCE: &str = "confirmed_tmux_absence";
pub(crate) const MAX_RECORDS: usize = 16;
const MAX_BYTES: u64 = 16 << 10;
const SCHEMA: u32 = 1;
const TOO_LARGE: &str = "clear ends exceed their size limit";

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

#[derive(Debug, PartialEq, Eq)]
pub enum Appended {
    Durable,
    PublishedUnsynced(String),
}

static WRITE: Mutex<()> = Mutex::new(());
static VERSIONS: LazyLock<Versions> = LazyLock::new(Mutex::default);

fn path(dir: &Path, channel: u64) -> PathBuf {
    dir.join(format!("{channel}.json"))
}

pub(crate) fn subscribe(channel: u64) -> watch::Receiver<u64> {
    version_sender(&VERSIONS, channel).subscribe()
}

pub fn read(runtime_root: &Path, channel: u64) -> Result<Vec<ClearEnd>, String> {
    read_in(&path(&runtime_root.join(DIR_NAME), channel))
}

fn read_in(path: &Path) -> Result<Vec<ClearEnd>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let records: super::EndRecords<Vec<ClearEnd>> =
        serde_json::from_reader(std::io::BufReader::new(file))
            .map_err(|error| error.to_string())?;
    if records.schema != SCHEMA {
        return Err(format!("clear ends schema {}", records.schema));
    }
    Ok(records.records)
}

pub fn append(runtime_root: &Path, record: ClearEnd) -> Result<Appended, String> {
    let dir = &runtime_root.join(DIR_NAME);
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let channel = record.channel;
    let target = path(dir, channel);
    durable::ensure_dir(dir).map_err(|error| error.to_string())?;
    durable::sweep_tmp(dir).map_err(|error| error.to_string())?;
    let mut records = read_in(&target)?;
    records.push(record);
    let mut records = &records[records.len().saturating_sub(MAX_RECORDS)..];
    let bytes = loop {
        let bytes = serde_json::to_vec(&super::EndRecords {
            schema: SCHEMA,
            records,
        })
        .map_err(|error| error.to_string())?;
        if bytes.len() as u64 <= MAX_BYTES {
            break bytes;
        }
        if records.len() == 1 {
            return Err(TOO_LARGE.into());
        }
        records = &records[1..];
    };
    let appended = durable::replace_checked(&target, &bytes)?
        .map_or(Appended::Durable, Appended::PublishedUnsynced);
    version_sender(&VERSIONS, channel).send_modify(|version| *version += 1);
    super::wake::wake(channel);
    Ok(appended)
}

impl OStore {
    pub(crate) fn first_claude_ends(&self, channel: u64) -> Result<Vec<ClearEnd>, String> {
        let root = self.root.parent().ok_or("the store has no runtime root")?;
        let mut records = read(root, channel)?;
        records.retain(|end| end.basis == "confirmed_clear");
        records.extend(
            read_in(&path(&root.join(ABSENT_DIR), channel))?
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
