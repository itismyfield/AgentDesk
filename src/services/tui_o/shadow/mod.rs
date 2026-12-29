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
pub(crate) const CODEX_ASYNC_QUESTION_VERSION: u32 = 18;
pub const IDENTITY_VERSION: u32 = CODEX_ASYNC_QUESTION_VERSION;

pub use crate::domain::unit_identity::{ShadowProvider, UnitKey, UnitKind};

use crate::services::turn_summary_line::Outcome;
impl UnitKey {
    pub(super) fn is_turn_summary(&self) -> bool {
        self.kind == UnitKind::Tool && self.native_key.ends_with(TURN_SUMMARY_SUFFIX)
    }

    pub(super) fn presentation(&self, end: Option<Outcome>) -> (bool, Option<&'static str>) {
        let body = self.kind == UnitKind::Body;
        let title = match end.filter(|_| body || self.is_turn_summary()) {
            Some(Outcome::ModelUnavailable) => Some("모델 확인"),
            Some(Outcome::Cancelled) => Some("답변 중단"),
            Some(Outcome::Completed) => Some("새 대화"),
            Some(_) => Some("답변 확인"),
            None => None,
        };
        (body, title)
    }

    pub(super) fn card_last_member(&self) -> Option<&str> {
        self.native_key
            .strip_suffix("#card")
            .filter(|_| self.kind == UnitKind::Tool)
    }
}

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

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceId {
    pub session_id: String,
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

#[cfg_attr(test, tracing::instrument(level = "trace", skip_all))]
pub fn source_key(source: &SourceId) -> String {
    use sha2::{Digest, Sha256};
    let SourceId {
        session_id,
        path,
        dev,
        ino,
    } = source;
    let input = format!("{session_id}\0{}\0{dev}\0{ino}", path.to_string_lossy());
    hex::encode(&Sha256::digest(input.as_bytes())[..16])
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRange {
    pub source: SourceId,
    pub start: u64,
    pub end: u64,
}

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceBinding {
    pub channel_id: u64,
    pub provider: ShadowProvider,
    pub source: SourceId,
}

pub trait CaptureSource: Send {
    fn source(&self) -> &SourceId;
    fn poll(&mut self, max_bytes: u64) -> CaptureOutcome;
}
