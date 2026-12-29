use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::services::tui_o::shadow::{ShadowProvider, SourceId, SourceRange, UnitKey, UnitKind};
use crate::services::tui_prompt_dedupe::{
    ClaudeWriterInput, extract_claude_writer_input_with_entry_id, is_claude_absorbed_remove,
    may_be_claude_queued_command,
};
pub(super) mod settlement;
pub(crate) use settlement::policy_proven;
pub use settlement::{Settled, Settlement};

pub(crate) type RecordId = (SourceId, u64, u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeOrigin {
    pub record: SourceRange,
    pub logical_session: String,
    pub binding_seq: u64,
    pub execution_nonce: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticeEvidence {
    pub record: SourceRange,
    pub raw_record: Vec<u8>,
    pub prompt: Option<String>,
    pub prompt_sha256: Option<String>,
    pub unit_key: Option<UnitKey>,
    pub payload: Option<String>,
    pub origin: Option<Box<NoticeOrigin>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RetainedOrigin {
    logical_session: String,
    binding_seq: u64,
    execution_nonce: String,
}

impl RetainedOrigin {
    fn at(self, record: SourceRange) -> NoticeOrigin {
        NoticeOrigin {
            record,
            logical_session: self.logical_session,
            binding_seq: self.binding_seq,
            execution_nonce: self.execution_nonce,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedNoticeEvidence {
    raw_record: Option<Vec<u8>>,
    raw_sha256: [u8; 32],
    absorbed_remove: bool,
    has_prompt: bool,
    pub prompt_sha256: Option<String>,
    pub unit_key: Option<UnitKey>,
    pub payload: Option<String>,
    payload_sha256: Option<[u8; 32]>,
    origin: Option<RetainedOrigin>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationSource {
    pub source: SourceId,
    pub lower: u64,
    pub upper: u64,
    pub prefix_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MigrationHistory {
    Fixed { lower: u64, upper: u64 },
    Unavailable { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationSnapshot {
    pub sources: Vec<MigrationSource>,
    pub binding_checkpoint: u64,
    pub history: MigrationHistory,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoticeEntry {
    Settled {
        record: SourceRange,
        settlement: Box<Settlement>,
    },
    Materialized {
        evidence: Box<NoticeEvidence>,
    },
    MigrationStarted {
        snapshot: MigrationSnapshot,
    },
    LegacyImported {
        input_key: UnitKey,
        msg_id: u64,
    },
    MigrationUnresolved {
        record: SourceRange,
        reason: String,
        candidates: Vec<u64>,
    },
}

impl NoticeEntry {
    pub fn records_scheduled_fire(&self) -> bool {
        let Self::Materialized { evidence } = self else {
            return false;
        };
        classified_input(&evidence.raw_record).is_ok_and(|input| input.scheduled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationDebt {
    pub reason: String,
    pub candidates: Vec<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoticeState {
    pub settled: HashMap<RecordId, Settlement>,

    pub migration: Option<MigrationSnapshot>,
    pub frozen_at: Option<chrono::DateTime<chrono::Utc>>,
    pub evidence: HashMap<RecordId, Box<RetainedNoticeEvidence>>,
    pub unresolved: HashMap<RecordId, MigrationDebt>,
    pub imported: BTreeMap<UnitKey, u64>,
    pub reserved_ids: BTreeSet<u64>,
}

const RELEASED: &str = "settled input notice keeps only its record digest";

impl From<&RecordId> for SourceRange {
    fn from((source, start, end): &RecordId) -> Self {
        Self {
            source: source.clone(),
            start: *start,
            end: *end,
        }
    }
}

fn record_id(record: &SourceRange) -> RecordId {
    (record.source.clone(), record.start, record.end)
}

fn merge<T: PartialEq>(kept: &mut Option<T>, next: Option<T>) -> Result<(), String> {
    if kept
        .as_ref()
        .zip(next.as_ref())
        .is_some_and(|(a, b)| a != b)
    {
        return Err("input notice materialized evidence changed".into());
    }
    if kept.is_none() {
        *kept = next;
    }
    Ok(())
}

impl NoticeEvidence {
    pub(crate) fn is_absorbed_remove(&self) -> bool {
        is_absorbed_remove(&self.raw_record)
    }

    pub(crate) fn command_row_uuid(&self) -> Option<String> {
        command_row_uuid(&self.raw_record)
    }

    fn validate(&self) -> Result<(), String> {
        let width = self.record.end.checked_sub(self.record.start);
        let bytes = self.raw_record.len() as u64;
        let physical = width == Some(bytes);
        if self.raw_record.is_empty()
            || (!physical && width != Some(bytes + 1))
            || (physical && (self.raw_record.contains(&b'\n') || self.origin.is_none()))
        {
            return Err("input notice has no complete record evidence".into());
        }
        if let Some(digest) = &self.prompt_sha256 {
            let expected = self
                .prompt
                .as_ref()
                .map(|prompt| hex::encode(Sha256::digest(prompt.as_bytes())));
            if expected.as_ref() != Some(digest) {
                return Err("input notice prompt digest mismatch".into());
            }
        }
        if let Some(key) = &self.unit_key
            && (key.kind != UnitKind::InputNotice
                || key.provider != ShadowProvider::Claude
                || key.native_key.trim().is_empty())
        {
            return Err("input notice has an invalid native key".into());
        }
        if physical || self.prompt.is_some() || self.unit_key.is_some() {
            let input = classified_input(&self.raw_record)?;
            if self
                .prompt
                .as_ref()
                .is_some_and(|kept| kept != &input.prompt)
                || self
                    .unit_key
                    .as_ref()
                    .is_some_and(|key| Some(&key.native_key) != input.uuid.as_ref())
            {
                return Err("input notice prompt or native key mismatches its raw record".into());
            }
        }
        if let Some(origin) = &self.origin
            && (origin.record != self.record
                || origin.logical_session.trim().is_empty()
                || origin.binding_seq == 0
                || origin.execution_nonce.trim().is_empty())
        {
            return Err("input notice origin does not match its record".into());
        }
        Ok(())
    }
}

fn classified_input(raw_record: &[u8]) -> Result<ClaudeWriterInput, String> {
    let raw = serde_json::from_slice(raw_record)
        .map_err(|_| "input notice classification record is invalid")?;
    extract_claude_writer_input_with_entry_id(&raw)
        .ok_or_else(|| "input notice classification evidence is not a native input".into())
}

fn is_absorbed_remove(raw_record: &[u8]) -> bool {
    let token = b"\"absorbed_mid_turn\"";
    raw_record
        .windows(token.len())
        .any(|window| window == token)
        && serde_json::from_slice(raw_record)
            .is_ok_and(|raw: serde_json::Value| is_claude_absorbed_remove(&raw))
}

fn command_row_uuid(raw_record: &[u8]) -> Option<String> {
    if !may_be_claude_queued_command(raw_record) {
        return None;
    }
    classified_input(raw_record).ok()?.command_row_uuid
}

impl RetainedNoticeEvidence {
    fn validated(evidence: NoticeEvidence) -> Result<Self, String> {
        evidence.validate()?;
        Ok(Self {
            raw_sha256: Sha256::digest(&evidence.raw_record).into(),
            absorbed_remove: is_absorbed_remove(&evidence.raw_record),
            raw_record: Some(evidence.raw_record),
            has_prompt: evidence.prompt.is_some(),
            prompt_sha256: evidence.prompt_sha256,
            unit_key: evidence.unit_key,
            payload: evidence.payload,
            payload_sha256: None,
            origin: evidence.origin.map(|origin| RetainedOrigin {
                logical_session: origin.logical_session,
                binding_seq: origin.binding_seq,
                execution_nonce: origin.execution_nonce,
            }),
        })
    }

    fn merged(&self, mut next: Self) -> Result<Self, String> {
        if self.raw_sha256 != next.raw_sha256 {
            return Err("input notice source record changed".into());
        }
        next.has_prompt |= self.has_prompt;
        merge(&mut next.prompt_sha256, self.prompt_sha256.clone())?;
        merge(&mut next.unit_key, self.unit_key.clone())?;
        next.payload_sha256 = self.payload_sha256;
        next.payload = match next.payload_sha256 {
            Some(_) => None,
            None => self.payload.clone().or(next.payload),
        };
        merge(&mut next.origin, self.origin.clone())?;
        Ok(next)
    }

    pub(crate) fn has_prompt(&self) -> bool {
        self.has_prompt
    }

    pub(crate) fn raw_record(&self) -> Option<&[u8]> {
        self.raw_record.as_deref()
    }

    pub(crate) fn same_record(&self, raw_record: &[u8]) -> bool {
        self.raw_sha256 == <[u8; 32]>::from(Sha256::digest(raw_record))
    }

    pub(crate) fn raw_sha256(&self) -> &[u8; 32] {
        &self.raw_sha256
    }

    pub(crate) fn has_payload(&self) -> bool {
        self.payload.is_some() || self.payload_sha256.is_some()
    }

    pub(crate) fn same_payload(&self, payload: &str) -> bool {
        match self.payload_sha256 {
            Some(digest) => digest == <[u8; 32]>::from(Sha256::digest(payload)),
            None => self.payload.as_deref() == Some(payload),
        }
    }

    fn release(&mut self) {
        self.raw_record = None;
        if let Some(payload) = self.payload.take() {
            self.payload_sha256 = Some(Sha256::digest(payload).into());
        }
    }

    pub(crate) fn prompt(&self) -> Result<Option<String>, String> {
        self.has_prompt
            .then(|| classified_input(self.raw_record().ok_or(RELEASED)?).map(|input| input.prompt))
            .transpose()
    }

    pub(crate) fn is_absorbed_remove(&self) -> bool {
        self.absorbed_remove
    }

    pub(crate) fn command_row_uuid(&self) -> Option<String> {
        self.raw_record().and_then(command_row_uuid)
    }

    pub(crate) fn matches_origin(&self, origin: &NoticeOrigin) -> bool {
        self.origin.as_ref().is_some_and(|kept| {
            kept.logical_session == origin.logical_session
                && kept.binding_seq == origin.binding_seq
                && kept.execution_nonce == origin.execution_nonce
        })
    }

    pub fn origin_at(&self, id: &RecordId) -> Option<NoticeOrigin> {
        self.origin.clone().map(|origin| origin.at(id.into()))
    }

    pub(crate) fn into_materialized(self, id: &RecordId) -> Result<NoticeEvidence, String> {
        let prompt = self.prompt()?;
        Ok(NoticeEvidence {
            raw_record: self.raw_record.ok_or(RELEASED)?,
            record: id.into(),
            prompt,
            prompt_sha256: self.prompt_sha256,
            unit_key: self.unit_key,
            payload: self.payload,
            origin: self.origin.map(|origin| Box::new(origin.at(id.into()))),
        })
    }

    fn canonical_digest(&self) -> Result<Option<&str>, String> {
        if self.unit_key.is_none() {
            return Ok(None);
        }
        match (self.has_prompt, self.prompt_sha256.as_deref()) {
            (true, Some(digest)) => Ok(Some(digest)),
            _ => Err("input notice native key has no canonical prompt digest".into()),
        }
    }

    fn complete(&self) -> bool {
        self.has_prompt
            && self.prompt_sha256.is_some()
            && self.unit_key.is_some()
            && self.has_payload()
            && self.origin.is_some()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl RetainedNoticeEvidence {
    pub fn materialized_for_test(&self, id: &RecordId) -> NoticeEvidence {
        self.clone().into_materialized(id).unwrap()
    }
}

impl MigrationSnapshot {
    fn contains(&self, record: &SourceRange) -> bool {
        self.sources.iter().any(|source| {
            source.source == record.source
                && source.lower <= record.start
                && record.start < source.upper
        })
    }

    fn contains_message(&self, msg_id: u64) -> bool {
        matches!(&self.history, MigrationHistory::Fixed { lower, upper } if *lower < msg_id && msg_id <= *upper)
    }
}

impl NoticeState {
    pub(super) fn apply(&mut self, entry: NoticeEntry) -> Result<Option<UnitKey>, String> {
        match entry {
            NoticeEntry::Settled { record, settlement } => return self.settle(record, *settlement),
            NoticeEntry::MigrationStarted { snapshot } => {
                let mut sources = HashSet::new();
                if snapshot.sources.iter().any(|source| {
                    source.lower > source.upper
                        || !sources.insert(source.source.clone())
                        || source.prefix_hash.len() != 64
                        || !source
                            .prefix_hash
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit())
                }) || match &snapshot.history {
                    MigrationHistory::Fixed { lower, upper } => lower > upper,
                    MigrationHistory::Unavailable { reason } => reason.trim().is_empty(),
                } {
                    return Err("invalid input notice migration snapshot".into());
                }
                if self
                    .migration
                    .as_ref()
                    .is_some_and(|kept| kept != &snapshot)
                {
                    return Err("input notice migration snapshot changed".into());
                }
                self.migration.get_or_insert(snapshot);
            }
            NoticeEntry::Materialized { evidence } => {
                let id = record_id(&evidence.record);
                let mut next = RetainedNoticeEvidence::validated(*evidence)?;
                if let Some(kept) = self.evidence.get(&id) {
                    next = kept.merged(next)?;
                }
                let digest = next.canonical_digest()?;
                for kept in self
                    .evidence
                    .values()
                    .filter(|kept| kept.unit_key.is_some() && kept.unit_key == next.unit_key)
                {
                    if kept.canonical_digest()? != digest {
                        return Err("input notice UUID changed its content".into());
                    }
                }
                let settled = self.settled.contains_key(&id);
                if settled {
                    next.release();
                }
                let terminal_key = settled.then(|| next.unit_key.clone()).flatten();
                self.evidence.insert(id, Box::new(next));
                return Ok(terminal_key);
            }
            NoticeEntry::LegacyImported { input_key, msg_id } => {
                let mut digest = None;
                for evidence in self
                    .evidence
                    .values()
                    .filter(|evidence| evidence.unit_key.as_ref() == Some(&input_key))
                {
                    let canonical = evidence.canonical_digest()?;
                    if digest.is_some() && digest != canonical {
                        return Err("input notice UUID changed its content".into());
                    }
                    digest = canonical;
                }
                if self.imported.get(&input_key) == Some(&msg_id) {
                    return Ok(Some(input_key));
                }
                let known = self.evidence.iter().any(|(id, evidence)| {
                    evidence.unit_key.as_ref() == Some(&input_key)
                        && evidence.complete()
                        && !self.unresolved.contains_key(id)
                        && self.migration.as_ref().is_some_and(|snapshot| {
                            snapshot.contains(&id.into()) && snapshot.contains_message(msg_id)
                        })
                });
                if !known
                    || self.imported.contains_key(&input_key)
                    || self.reserved_ids.contains(&msg_id)
                    || self
                        .unresolved
                        .keys()
                        .any(|id| self.evidence[id].unit_key.as_ref() == Some(&input_key))
                {
                    return Err("input notice legacy receipt is not uniquely attributable".into());
                }
                self.reserved_ids.insert(msg_id);
                self.imported.insert(input_key.clone(), msg_id);
                return Ok(Some(input_key));
            }
            NoticeEntry::MigrationUnresolved {
                record,
                reason,
                candidates,
            } => {
                let id = record_id(&record);
                if reason.trim().is_empty()
                    || candidates.contains(&0)
                    || !self.evidence.contains_key(&id)
                    || !self
                        .migration
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.contains(&record))
                    || self.evidence[&id]
                        .unit_key
                        .as_ref()
                        .is_some_and(|key| self.imported.contains_key(key))
                {
                    return Err("invalid unresolved input notice migration".into());
                }
                let debt = MigrationDebt { reason, candidates };
                if self.unresolved.get(&id).is_some_and(|kept| kept != &debt) {
                    return Err("input notice migration result changed".into());
                }
                self.reserved_ids.extend(&debt.candidates);
                self.unresolved.entry(id).or_insert(debt);
            }
        }
        Ok(None)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl NoticeState {
    pub fn apply_for_test(&mut self, entry: NoticeEntry) -> Result<Option<UnitKey>, String> {
        self.apply(entry)
    }
}
