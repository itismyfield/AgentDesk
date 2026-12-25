//! Shared transcript capture, identity and derivation support for the output track.

pub mod binding_reader;
pub mod capture;

pub mod identity;
mod recap;
pub(super) mod seal;
pub mod unit_plan;

pub mod tap;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const MAX_READ_BYTES: u64 = 1024 * 1024;
pub const THINKING_LABEL: &str = "-# 💭 생각\n";
pub const TURN_SUMMARY_SUFFIX: &str = "#turn_end";
pub const THINKING_LABEL_VERSION: u32 = 9;
pub const THINKING_FENCE_REPAIR_VERSION: u32 = 10;
pub const SAFETY_CLASSIFIER_VERSION: u32 = 11;
pub(crate) const CODEX_TERMINAL_ERROR_VERSION: u32 = 12;
pub const SAFETY_REFUSAL_VERSION: u32 = 13;
pub const CODEX_ASYNC_MESSAGE_VERSION: u32 = 14;
pub const CODEX_REASONING_SUMMARY_VERSION: u32 = 15;
pub(crate) const CODEX_BODYLESS_ABORT_VERSION: u32 = 16;
pub(crate) const CODEX_ERROR_FOOTER_VERSION: u32 = 17;
/// Raised when unit identity, turn extraction or historical rules change; old samples do not mix.
pub const IDENTITY_VERSION: u32 = CODEX_ERROR_FOOTER_VERSION;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowProvider {
    Claude,
    Codex,
}

impl ShadowProvider {
    pub fn parse(provider: &str) -> Option<Self> {
        match provider {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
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

impl UnitKey {
    pub(super) fn is_turn_summary(&self) -> bool {
        self.kind == UnitKind::Tool && self.native_key.ends_with(TURN_SUMMARY_SUFFIX)
    }

    pub(super) fn card_last_member(&self) -> Option<&str> {
        self.native_key
            .strip_suffix("#card")
            .filter(|_| self.kind == UnitKind::Tool)
    }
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
