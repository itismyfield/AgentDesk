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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_through: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segment_manifests: Vec<SegmentManifest>,
    pub open_holes: Vec<ReplayHole>,
}

impl SettledReplayProof {
    pub(in crate::services::tui_o) fn scope(&self) -> ReplayScope {
        (self.bind_seq, self.owed_from, self.projection)
    }

    pub(super) fn inherit_manifests(&mut self, old: &mut Self, retained: u64) -> bool {
        if self.previous_through != Some(old.captured_through)
            || self.scope() != old.scope()
            || self.identity_version != old.identity_version
            || (self.captured_through == old.captured_through
                && self.prefix_hash != old.prefix_hash)
        {
            return false;
        }
        let (from, end) = self.segment_manifests.first().map_or(
            (old.segment_manifests.len(), old.captured_through),
            |first| {
                (
                    old.segment_manifests
                        .partition_point(|s| s.start < first.start),
                    self.segment_manifests.last().map_or(0, |last| last.end),
                )
            },
        );
        if end != self.captured_through
            || self.segment_manifests.first().is_some_and(|first| {
                old.segment_manifests[..from]
                    .last()
                    .is_some_and(|last| last.end > retained && last.end != first.start)
            })
        {
            return false;
        }
        old.segment_manifests.truncate(from);
        old.segment_manifests.retain(|seg| seg.end > retained);
        old.segment_manifests.append(&mut self.segment_manifests);
        self.segment_manifests = std::mem::take(&mut old.segment_manifests);
        self.previous_through = None;
        true
    }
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
