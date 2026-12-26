//! Confirmed Claude pane ends. A `!clear` can prove an existing writer's next hop.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub use super::end_file::Appended;
use super::end_file::{self, Records, SCHEMA};
use super::{ChannelStore, durable};
use crate::services::tui_o::shadow::SourceId;

pub(crate) const DIR_NAME: &str = "o_clear_ends";
/// Records kept per channel; an older one only proves a hop O has not applied yet.
pub(crate) const MAX_RECORDS: usize = 16;
const MAX_BYTES: u64 = 16 << 10;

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

static WRITE: Mutex<()> = Mutex::new(());

fn path(root: &Path, channel: u64) -> PathBuf {
    root.join(DIR_NAME).join(format!("{channel}.json"))
}

/// Bumped after each append that published a record of `channel`.
pub(crate) fn subscribe(channel: u64) -> watch::Receiver<u64> {
    end_file::subscribe(DIR_NAME, channel)
}

/// The channel's records, oldest first; a missing file has none.
pub fn read(runtime_root: &Path, channel: u64) -> Result<Vec<ClearEnd>, String> {
    let Some(bytes) =
        end_file::read_bounded(fs::File::open(path(runtime_root, channel)), MAX_BYTES)?
    else {
        return Ok(Vec::new());
    };
    let records: Records<ClearEnd> =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if records.schema != SCHEMA {
        return Err(format!("clear ends schema {}", records.schema));
    }
    Ok(records.records)
}

/// Adds `record`, dropping the oldest past `MAX_RECORDS`; an error means nothing was published.
pub fn append(runtime_root: &Path, record: ClearEnd) -> Result<Appended, String> {
    let _write = WRITE.lock().unwrap_or_else(PoisonError::into_inner);
    let channel = record.channel;
    let mut records = read(runtime_root, channel).unwrap_or_default();
    records.push(record);
    let excess = records.len().saturating_sub(MAX_RECORDS);
    records.drain(..excess);
    let schema = SCHEMA;
    let bytes = serde_json::to_vec(&Records { schema, records }).map_err(|e| e.to_string())?;
    let bytes = end_file::bounded(bytes, MAX_BYTES)?;
    let target = path(runtime_root, channel);
    let written = durable::replace_in_dir(&target, &bytes);
    let appended = end_file::published(&target, &bytes, written)?;
    end_file::announce(DIR_NAME, channel);
    Ok(appended)
}

#[cfg(test)]
#[path = "clear_end_tests.rs"]
mod tests;

impl ChannelStore {
    /// The clear ends of this channel, read beside the store under the same runtime root.
    pub(crate) fn clear_ends(&self) -> Result<Vec<ClearEnd>, String> {
        read(self.runtime_root()?, self.init.channel)
    }
}
