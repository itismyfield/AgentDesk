use std::ops::Range;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::services::tui_o::shadow::{SourceId, SourceRange};

pub(in crate::services::tui_o) const MAX_HOLES: usize = 96;
pub(in crate::services::tui_o) type ReplayScope = (u64, u64, u8);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledCoord {
    pub source: SourceId,
    pub range: Range<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::services::tui_o) replay: Option<Box<SettledReplayProof>>,
}

impl SettledCoord {
    pub(crate) fn new(source: SourceId, range: Range<u64>) -> Self {
        Self {
            source,
            range,
            replay: None,
        }
    }
}

impl From<SourceRange> for SettledCoord {
    fn from(record: SourceRange) -> Self {
        Self::new(record.source, record.start..record.end)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::tui_o) struct SettledReplayProof {
    pub captured_through: u64,
    pub prefix_hash: String,
    pub bind_seq: u64,
    pub owed_from: u64,
    pub projection: u8,
    pub identity_version: u32,
    pub captured_any: bool,
    pub segment_manifests: Vec<SegmentManifest>,
    pub open_holes: Vec<ReplayHole>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::tui_o) struct SegmentManifest {
    pub start: u64,
    pub end: u64,
    pub body_len: u64,
    pub body_inode: u64,
    pub identity_version: u32,
    pub modified: SystemTime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::services::tui_o) struct ReplayHole {
    pub seg_start: u64,
    pub file_pos: u64,
    pub byte_len: u64,
    pub source_range: Range<u64>,
}

impl super::LedgerState {
    pub(in crate::services::tui_o::store) fn settled_replay(
        &self,
        source: &SourceId,
    ) -> Option<&SettledReplayProof> {
        self.settled_replay.get(source).map(Box::as_ref)
    }

    pub(super) fn remember_replay(&mut self, coord: Option<SettledCoord>) {
        if self.violation.is_none()
            && let Some(SettledCoord {
                source,
                range,
                replay: Some(proof),
            }) = coord
            && range.start < range.end
            && range.end <= proof.captured_through
            && self
                .settled_replay(&source)
                .is_none_or(|old| old.captured_through <= proof.captured_through)
        {
            self.settled_replay.insert(source, proof);
        }
    }
}
