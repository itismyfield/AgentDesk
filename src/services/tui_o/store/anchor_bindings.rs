use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};

use super::{ChannelStore, durable};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::tui_o::shadow::SourceId;

pub(super) const FILE: &str = "anchor_bindings.jsonl";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AnchorBinding {
    pub(crate) source: SourceId,
    pub(crate) run_start: u64,
    pub(crate) anchor: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) joined: Vec<u64>,
}

impl ChannelStore {
    pub(crate) fn anchor_bindings(&self) -> io::Result<Vec<AnchorBinding>> {
        let bytes = match std::fs::read(self.dir.join(FILE)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            other => other?,
        };
        Ok(bytes
            .split_inclusive(|b| *b == b'\n')
            .filter(|line| line.ends_with(b"\n"))
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect())
    }

    pub(crate) fn record_anchor(&self, binding: &AnchorBinding) -> io::Result<()> {
        let _publication =
            super::source_refresh::snapshot(&self.dir).map_err(|error| match error {
                super::StoreError::Io(error) => error,
                other => io::Error::other(format!("{other:?}")),
            })?;
        let path = self.dir.join(FILE);
        let created = !path.try_exists()?;
        let mut line = serde_json::to_vec(binding).map_err(io::Error::other)?;
        line.push(b'\n');
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        let mut file = durable::LockedFile::lock(file)?;
        if created {
            fsync_parent_dir(&path)?;
        }
        let len = file.metadata()?.len();
        let mut end = len;
        let mut buffer = [0; 4096];
        while end > 0 {
            let start = end.saturating_sub(buffer.len() as u64);
            file.seek(SeekFrom::Start(start))?;
            let bytes = &mut buffer[..(end - start) as usize];
            file.read_exact(bytes)?;
            if let Some(index) = bytes.iter().rposition(|byte| *byte == b'\n') {
                end = start + index as u64 + 1;
                break;
            }
            end = start;
        }
        if end < len {
            durable::truncate_synced(&path, end)?;
        }
        durable::append_file_synced(&mut file, &path, &line)
    }
}
