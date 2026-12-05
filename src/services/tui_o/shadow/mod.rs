//! Shared transcript capture, identity and derivation support for the output track.

pub mod binding_reader;
pub mod capture;

pub mod identity;
mod recap;
pub mod seal;
pub mod unit_plan;

pub mod tap;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const MAX_READ_BYTES: u64 = 1024 * 1024;
pub const THINKING_LABEL_VERSION: u32 = 9;
pub const THINKING_FENCE_REPAIR_VERSION: u32 = 10;
/// Raised when unit identity, turn extraction or historical rules change; old samples do not mix.
pub const IDENTITY_VERSION: u32 = THINKING_FENCE_REPAIR_VERSION;

/// Estimate occupied map entries and their owned values. Sample heap lengths so logging
/// does not walk the whole replayed history. Table slack and node overhead are omitted.
pub(super) fn estimate_map_bytes<'a, K: 'a, V: 'a>(
    entries: impl ExactSizeIterator<Item = (&'a K, &'a V)>,
    heap_bytes: impl FnMut((&'a K, &'a V)) -> usize,
) -> usize {
    let len = entries.len();
    let sampled = len.min(128);
    if sampled == 0 {
        return 0;
    }
    let heap: usize = entries.take(sampled).map(heap_bytes).sum();
    len * size_of::<(K, V)>() + heap.saturating_mul(len) / sampled
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowProvider {
    Claude,
    Codex,
    Antigravity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    Body,
    Tool,
    ToolResult,
    InputNotice,
    Recap,
    /// An image a tool read, posted as an attachment; only the tool-image writer path creates it.
    ToolImage,
}

/// Unit identity; session id is deliberately absent so forked sources inherit keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UnitKey {
    pub channel_id: u64,
    pub provider: ShadowProvider,
    pub native_key: String,
    pub kind: UnitKind,
}

/// A borrowed unit identity with the same field order for hashing as `UnitKey`.
#[derive(Clone, Copy, Hash)]
pub(super) struct UnitKeyRef<'a> {
    pub channel_id: u64,
    pub provider: ShadowProvider,
    pub native_key: &'a str,
    pub kind: UnitKind,
}

impl<'a> From<&'a UnitKey> for UnitKeyRef<'a> {
    fn from(key: &'a UnitKey) -> Self {
        Self {
            channel_id: key.channel_id,
            provider: key.provider,
            native_key: &key.native_key,
            kind: key.kind,
        }
    }
}

impl UnitKeyRef<'_> {
    pub(super) fn unit_hash(self) -> u64 {
        let mut hash = DefaultHasher::new();
        self.hash(&mut hash);
        hash.finish()
    }

    pub(super) fn into_owned(self) -> UnitKey {
        UnitKey {
            channel_id: self.channel_id,
            provider: self.provider,
            native_key: self.native_key.to_owned(),
            kind: self.kind,
        }
    }
}

/// Transcript identity: a path is the same source only while dev/ino stay equal.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceId {
    pub session_id: String,
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRange {
    pub source: SourceId,
    pub start: u64,
    pub end: u64,
}

/// One split piece of a sealed unit; `units` counts UTF-16 code units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PieceDigest {
    pub index: u32,
    pub units: u32,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceAnomalyKind {
    Missing,
    Replaced,
    Shrunk,
    PrefixMismatch,
    Unreadable,
    Oversized,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceAnomaly {
    pub source: SourceId,
    pub kind: SourceAnomalyKind,
    pub captured_through: u64,
    pub detail: String,
}

/// One newline-terminated record; `line` excludes the newline and `end` includes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedRecord {
    pub start: u64,
    pub end: u64,
    pub line: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureBatch {
    pub source: SourceId,
    pub records: Vec<CapturedRecord>,
    pub captured_through: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Batch(CaptureBatch),
    Anomaly(SourceAnomaly),
}

/// Which channel/provider a captured source currently feeds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    pub channel_id: u64,
    pub provider: ShadowProvider,
    pub source: SourceId,
}

/// capture -> derive boundary: yields complete records from one source.
pub trait CaptureSource: Send {
    fn source(&self) -> &SourceId;
    fn poll(&mut self, max_bytes: u64) -> CaptureOutcome;
}
