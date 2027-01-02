use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use self::{exclusions::Exclusions, input_notices::NoticeOrigin};
use super::rotation::BoundaryEvidence;
use super::{StoreError, damage};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::cluster::intake_router_hook::owner_record::output::Artifact;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, UnitKey, UnitKind};
use crate::services::turn_summary_line::Outcome;

mod byte_estimates;
pub(in crate::services::tui_o) use byte_estimates::LedgerBytes;
pub(in crate::services::tui_o) mod exclusion_reason;
mod exclusions;
pub mod input_notices;
mod piece;
pub(in crate::services::tui_o) use piece::PieceDetails;
pub use piece::PieceRecord;
mod replay;
mod reply_to;
pub(in crate::services::tui_o) mod settlement;
pub(in crate::services::tui_o) use settlement::SettledCoord;
#[cfg(any(test, feature = "test-support"))]
mod test_access;
#[cfg(any(test, feature = "test-support"))]
pub use test_access::{append_for_test, prepared_payloads_for_test, recover_for_test};
pub(in crate::services::tui_o) mod tool_cards;
mod tool_images;
#[cfg(test)]
mod tool_images_tests;

const POST_ORDER_SKEW_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum PreparedNotice {
    Plain(Outcome),
    Resend { outcome: Outcome, message: u64 },
}

impl PreparedNotice {
    pub fn outcome(self) -> Outcome {
        match self {
            Self::Plain(outcome) | Self::Resend { outcome, .. } => outcome,
        }
    }

    pub fn resend_to(self) -> Option<u64> {
        match self {
            Self::Resend { message, .. } => Some(message),
            Self::Plain(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalRetryMark {
    Budget,
    Attempt { root_serial: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LedgerEntry {
    ThoughtTranslation {
        seen: Box<PostConfirmation>,
        payload: String,
    },
    ToolCard {
        entry: Box<tool_cards::CardEntry>,
    },
    InputNotice {
        entry: Box<input_notices::NoticeEntry>,
    },
    ToolImage,
    OperatorResume {
        rejected_serial: u64,
        approval_id: uuid::Uuid,
        operator: String,
        reason: String,
        at: DateTime<Utc>,
    },
    OutputOrigin {
        serial: u64,
        artifact: Artifact,
    },
    ReplyTo {
        serial: u64,
        anchor: u64,
    },
    Prepared {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_card_members: Vec<String>,
        serial: u64,
        unit_key: UnitKey,
        piece_index: u32,
        payload: String,
        anchor_id: u64,
        epoch: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_retry: Option<LocalRetryMark>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notice_origin: Option<Box<NoticeOrigin>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<PreparedNotice>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[serde(deserialize_with = "reply_to::present")]
        reply_to: Option<Option<u64>>,
    },
    Posted {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_card_members: Vec<String>,
        serial: u64,
        msg_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        confirmation: Option<Box<PostConfirmation>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_coord: Option<SettledCoord>,
    },
    Rejected {
        serial: u64,
        status: u16,
    },
    NotFound {
        serial: u64,
    },
    NotSent {
        serial: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<DateTime<Utc>>,
    },
    Ambiguous {
        serial: u64,
        candidates: Vec<u64>,
    },
    Unresolved {
        serial: u64,
        reason: String,
    },
    Excluded {
        unit_key: UnitKey,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settled_coord: Option<SettledCoord>,
    },
    SpoolGc {
        source: SourceId,
        segment_start: u64,
        through: u64,
    },
    BoundaryResolved {
        source: SourceId,
        from: u64,
        excluded_range: Range<u64>,
        operator: String,
        at: DateTime<Utc>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<Box<BoundaryEvidence>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostConfirmation {
    version: u8,
    serial: u64,
    unit_key: UnitKey,
    piece_index: u32,
    msg_id: u64,
    bot_id: u64,
    payload_sha256: String,
}

impl PostConfirmation {
    pub(crate) fn new(serial: u64, piece: &PieceRecord, msg_id: u64, bot_id: u64) -> Self {
        Self::readback(serial, piece, msg_id, bot_id, &piece.payload)
    }

    pub(crate) fn readback(
        serial: u64,
        piece: &PieceRecord,
        msg_id: u64,
        bot_id: u64,
        source: &str,
    ) -> Self {
        Self {
            version: 1,
            serial,
            unit_key: piece.unit_key.clone(),
            piece_index: piece.piece_index,
            msg_id,
            bot_id,
            payload_sha256: hex::encode(Sha256::digest(source.as_bytes())),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct LedgerLine<E = LedgerEntry> {
    pub(super) at: DateTime<Utc>,
    pub(super) entry: E,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PieceOutcome {
    Posted(u64),
    Rejected(u16),
    NotFound,
    NotSent,
    Ambiguous(Box<Vec<u64>>),
    Unresolved(Box<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeApproval {
    pub rejected_serial: u64,
    pub approval_id: uuid::Uuid,
    pub operator: String,
    pub reason: String,
    pub at: DateTime<Utc>,
    pub consumed_serial: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceDisposition {
    Fresh,
    Blocked { serial: u64, status: u16 },
    Authorized { rejected_serial: u64 },
    Open { serial: u64 },
    Settled,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static PIECE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(in crate::services::tui_o) type Prefix = (u64, ShadowProvider, UnitKind);

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::services::tui_o) enum CompactKey {
    Tool([u8; 24]),
    Message([u8; 24], u16),
    Uuid(uuid::Uuid, bool),
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::services::tui_o) enum ResultKey<S> {
    Compact(CompactKey),
    Text(S),
}

pub(in crate::services::tui_o) type CardKey = ResultKey<Box<str>>;
pub(in crate::services::tui_o) type CardMap<V> =
    BTreeMap<Prefix, hashbrown::HashMap<Arc<CardKey>, V, RandomState>>;

pub(in crate::services::tui_o) type CardSnapshot = BTreeMap<Prefix, exclusions::CardCalls>;

pub(in crate::services::tui_o) fn prefix(key: &UnitKey) -> Prefix {
    (key.channel_id, key.provider, key.kind)
}

type ExclusionReasons = HashMap<Box<str>, exclusion_reason::ExclusionReason>;

#[derive(Clone, Debug, Default, Eq)]
struct TextExclusions {
    initial: Arc<ExclusionReasons>,
    updates: ExclusionReasons,
}

#[derive(Clone, Debug, Default)]
pub(in crate::services::tui_o) struct NativeExclusions {
    initial: Arc<hashbrown::HashTable<exclusions::ResultEntry>>,
    updates: hashbrown::HashTable<exclusions::ResultEntry>,
    hasher: RandomState,
}

#[derive(Clone, Debug, Default)]
struct Latest {
    serials: hashbrown::HashTable<u64>,
    hasher: RandomState,
}

impl PartialEq for Latest {
    fn eq(&self, other: &Self) -> bool {
        self.serials.iter().collect::<BTreeSet<_>>() == other.serials.iter().collect()
    }
}

impl Eq for Latest {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LedgerState {
    anchor: u64,
    floor: u64,
    posted: HashSet<u64>,
    next_serial: u64,
    open_serial: Option<u64>,
    pieces: BTreeMap<u64, Box<PieceRecord>>,
    budget_roots: BTreeSet<u64>,
    unsent_originals: BTreeMap<u64, Option<u64>>,
    output_origins: Vec<(u64, Arc<Artifact>)>,
    reply_tos: BTreeMap<u64, u64>,
    latest: Latest,
    excluded: Exclusions,
    settled_replay: HashMap<SourceId, Box<settlement::SettledReplayProof>>,
    since_replay: Option<(SourceId, HashSet<UnitKey>)>,
    gc: HashMap<SourceId, Vec<(u64, u64)>>,
    resolved: HashMap<SourceId, (u64, Option<Box<BoundaryEvidence>>)>,
    violation: Option<String>,
    approvals: BTreeMap<u64, ResumeApproval>,
    input_notices: input_notices::NoticeState,
    tool_cards: tool_cards::Cards,
}

const CLEAR_REJECTED: &str = "clear_rejected";

impl super::ChannelStore {
    pub(crate) fn clear_rejected(&mut self) -> Result<(), StoreError> {
        if let Some(detail) = self.ledger().violation() {
            return Err(damage(detail.to_owned()));
        }
        while let Some((serial, _)) = self.ledger().blocked() {
            let piece = self
                .ledger()
                .piece(serial)
                .ok_or_else(|| damage("missing rejected piece"))?;
            self.append_ledger(LedgerEntry::Excluded {
                unit_key: piece.unit_key.clone(),
                reason: CLEAR_REJECTED.into(),
                settled_coord: None,
            })?;
        }
        Ok(())
    }
}

impl LedgerState {
    pub(in crate::services::tui_o::store) fn settled_replay(
        &self,
        source: &SourceId,
    ) -> Option<&settlement::SettledReplayProof> {
        self.settled_replay.get(source).map(Box::as_ref)
    }

    fn remember_replay(&mut self, coord: Option<SettledCoord>) {
        if self.violation.is_none()
            && let Some(SettledCoord {
                source,
                range,
                replay: Some(mut proof),
            }) = coord
            && range.start < range.end
            && range.end <= proof.captured_through
            && self
                .settled_replay(&source)
                .is_none_or(|old| old.captured_through <= proof.captured_through)
        {
            if proof.previous_through.is_some() {
                let retained = self.gc_through(&source).unwrap_or(0);
                let Some(old) = self.settled_replay.get_mut(&source) else {
                    return;
                };
                if !proof.inherit_manifests(old, retained) {
                    return;
                }
            }
            self.since_replay = Some((source.clone(), HashSet::new()));
            self.settled_replay.insert(source, proof);
        }
    }

    pub(in crate::services::tui_o::store) fn in_replay_prefix(
        &self,
        source: &SourceId,
        proof: &settlement::SettledReplayProof,
        key: &UnitKey,
    ) -> bool {
        let logged = (self.settled_replay(source)).is_some_and(|last| std::ptr::eq(last, proof));
        let later = (self.since_replay.as_ref())
            .is_some_and(|(of, keys)| logged && of == source && keys.contains(key));
        !later && (self.excluded(key).is_some() || self.latest_piece(key, 0).is_some())
    }

    fn note_unit(&mut self, key: &UnitKey) {
        let known = self.excluded(key).is_some() || self.latest_piece(key, 0).is_some();
        if !known && let Some((_, keys)) = &mut self.since_replay {
            keys.insert(key.clone());
        }
    }

    fn starting_at(initial_anchor: u64) -> Self {
        Self {
            anchor: initial_anchor,
            floor: initial_anchor,
            ..Self::default()
        }
    }

    pub fn output_origin(&self, serial: u64) -> Option<&Artifact> {
        let index = self
            .output_origins
            .binary_search_by_key(&serial, |(id, _)| *id)
            .ok()?;
        Some(self.output_origins[index].1.as_ref())
    }

    pub fn anchor(&self) -> u64 {
        self.anchor
    }

    pub fn unresolved_count(&self) -> usize {
        self.pieces
            .values()
            .filter(|p| matches!(p.outcome, Some(PieceOutcome::Unresolved(_))))
            .count()
    }

    pub fn next_serial(&self) -> u64 {
        self.next_serial
    }

    pub fn input_notices(&self) -> &input_notices::NoticeState {
        &self.input_notices
    }

    pub fn unresolved(&self) -> Option<(u64, &PieceRecord)> {
        let serial = self.open_serial?;
        Some((serial, self.pieces.get(&serial)?.as_ref()))
    }

    pub fn piece(&self, serial: u64) -> Option<&PieceRecord> {
        #[cfg(any(test, feature = "test-support"))]
        PIECE_READS.with(|reads| reads.set(reads.get() + 1));
        self.pieces.get(&serial).map(Box::as_ref)
    }

    pub(crate) fn budget_roots(&self, from: u64) -> impl Iterator<Item = u64> + '_ {
        self.budget_roots.range(from..).copied()
    }

    fn index_prepared(&mut self, serial: u64, piece: PieceRecord) {
        let queued = piece.local_retry.is_none();
        let hasher = &self.latest.hasher;
        let serials = &mut self.latest.serials;
        if let Some(old) = self.pieces.insert(serial, Box::new(piece))
            && let Ok(entry) =
                serials.find_entry(hasher.hash_one(old.identity()), |&id| id == serial)
        {
            entry.remove();
        }
        let key = self.pieces[&serial].identity();
        let mut previous = None;
        serials
            .entry(
                hasher.hash_one(key),
                |id| self.pieces[id].identity() == key,
                |id| hasher.hash_one(self.pieces[id].identity()),
            )
            .and_modify(|&mut id| previous = Some(id))
            .insert(serial);
        self.budget_roots.remove(&serial);
        let previous = previous.and_then(|id| {
            self.budget_roots.remove(&id);
            self.pieces.get(&id).map(|piece| (id, &piece.outcome))
        });
        let resumes = match previous {
            None => Some(None),
            Some((id, Some(PieceOutcome::Rejected(_)))) => Some(self.approval(id).map(|_| id)),
            Some((id, _)) => self.unsent_originals.remove(&id),
        };
        if queued && let Some(resumes) = resumes {
            self.unsent_originals.insert(serial, resumes);
        }
    }

    pub fn latest_piece(
        &self,
        unit_key: &UnitKey,
        piece_index: u32,
    ) -> Option<(u64, &PieceRecord)> {
        let key = (unit_key, piece_index);
        let hash = self.latest.hasher.hash_one(key);
        let mut found = None;
        self.latest.serials.find(hash, |serial| {
            let piece = self.pieces[serial].as_ref();
            found = (piece.identity() == key).then_some((*serial, piece));
            found.is_some()
        })?;
        found
    }

    fn latest_pieces(&self) -> impl Iterator<Item = &PieceRecord> {
        self.latest
            .serials
            .iter()
            .map(|serial| self.pieces[serial].as_ref())
    }

    pub fn excluded(&self, unit_key: &UnitKey) -> Option<&str> {
        self.excluded.get(unit_key)
    }

    pub fn approval(&self, rejected_serial: u64) -> Option<&ResumeApproval> {
        self.approvals.get(&rejected_serial)
    }

    pub fn disposition(&self, key: &UnitKey, index: u32) -> PieceDisposition {
        let Some((serial, piece)) = self.latest_piece(key, index) else {
            return PieceDisposition::Fresh;
        };
        match piece.outcome {
            Some(PieceOutcome::Rejected(_))
                if self.is_display(key) || self.excluded(key) == Some(CLEAR_REJECTED) =>
            {
                PieceDisposition::Settled
            }
            Some(PieceOutcome::Rejected(status)) => {
                if self
                    .approval(serial)
                    .is_some_and(|approval| approval.consumed_serial.is_none())
                {
                    PieceDisposition::Authorized {
                        rejected_serial: serial,
                    }
                } else {
                    PieceDisposition::Blocked { serial, status }
                }
            }
            None => PieceDisposition::Open { serial },
            Some(PieceOutcome::NotSent) => match self.unsent_originals.get(&serial) {
                Some(&Some(rejected_serial)) => PieceDisposition::Authorized { rejected_serial },
                Some(None) => PieceDisposition::Fresh,
                None => PieceDisposition::Settled,
            },
            Some(_) => PieceDisposition::Settled,
        }
    }

    pub(super) fn delivered(&self, key: &UnitKey, index: u32) -> bool {
        (self.settled_exclusion(key, index) && !self.tool_cards.awaits_card(key))
            || self
                .latest_piece(key, index)
                .is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_))))
    }

    pub(super) fn foreign_posts_settled(&self, channel: u64) -> bool {
        let posted = |key: &UnitKey, index| key.channel_id == channel && self.delivered(key, index);
        self.violation().is_none()
            && self.unresolved().is_none()
            && self
                .latest_pieces()
                .all(|piece| posted(&piece.unit_key, piece.piece_index))
            && self.tool_cards().all(|(key, _)| posted(&key, 0))
            && self.input_notices.unresolved.is_empty()
            && self
                .input_notices
                .evidence
                .iter()
                .all(|(id, evidence)| self.input_notices.terminal(self, id, evidence))
    }

    pub fn blocked(&self) -> Option<(u64, u16)> {
        self.pieces.values().find_map(|piece| {
            match self.disposition(&piece.unit_key, piece.piece_index) {
                PieceDisposition::Blocked { serial, status } => Some((serial, status)),
                _ => None,
            }
        })
    }

    pub fn resume_pieces(&self) -> impl Iterator<Item = (u64, &PieceRecord)> {
        self.approvals.keys().filter_map(|&rejected| {
            let original = self.piece(rejected)?;
            let (serial, latest) = self.latest_piece(&original.unit_key, original.piece_index)?;
            if self.excluded(&original.unit_key).is_some() {
                return None;
            }
            let pending = matches!(self.disposition(&original.unit_key, original.piece_index),
                PieceDisposition::Authorized { rejected_serial } if rejected_serial == rejected);
            let open = self.unsent_originals.get(&serial) == Some(&Some(rejected));
            (pending || open).then_some((rejected, latest))
        })
    }

    pub(super) fn can_resume(&self, serial: u64) -> bool {
        let Some(piece) = self.piece(serial) else {
            return false;
        };
        self.violation.is_none()
            && self.excluded(&piece.unit_key) != Some(CLEAR_REJECTED)
            && self.open_serial.is_none()
            && matches!(piece.outcome, Some(PieceOutcome::Rejected(400 | 403 | 404)))
            && !matches!(piece.local_retry, Some(LocalRetryMark::Attempt { .. }))
            && self
                .latest_piece(&piece.unit_key, piece.piece_index)
                .is_some_and(|(latest, _)| latest == serial)
            && !self.pieces.values().any(|other| {
                other.unit_key == piece.unit_key
                    && other.piece_index == piece.piece_index
                    && matches!(other.outcome, Some(PieceOutcome::Posted(_)))
            })
    }

    pub fn gc_through(&self, source: &SourceId) -> Option<u64> {
        self.gc_segments(source).last().map(|&(_, through)| through)
    }

    pub fn gc_segments(&self, source: &SourceId) -> &[(u64, u64)] {
        self.gc.get(source).map_or(&[], Vec::as_slice)
    }

    pub fn boundary_resolved(&self, source: &SourceId) -> Option<u64> {
        self.resolved.get(source).map(|(from, _)| *from)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn boundary_evidence_for_test(&self, source: &SourceId) -> Option<&BoundaryEvidence> {
        self.boundary_evidence(source)
    }

    pub(crate) fn boundary_evidence(&self, source: &SourceId) -> Option<&BoundaryEvidence> {
        self.resolved.get(source)?.1.as_deref()
    }

    pub fn violation(&self) -> Option<&str> {
        self.violation.as_deref()
    }

    fn violate(&mut self, detail: String) {
        self.violation.get_or_insert(detail);
    }

    fn reordered_post(&self, msg_id: u64) -> bool {
        msg_id > self.floor
            && !self.posted.contains(&msg_id)
            && (self.anchor >> 22).saturating_sub(msg_id >> 22) <= POST_ORDER_SKEW_MS
    }

    pub(super) fn apply(&mut self, at: DateTime<Utc>, entry: LedgerEntry) {
        self.apply_with_posted_payload(at, entry, false, false);
    }

    fn apply_with_posted_payload(
        &mut self,
        at: DateTime<Utc>,
        entry: LedgerEntry,
        posted_payload_nonblank: bool,
        posted_payload_thinking: bool,
    ) {
        match entry {
            LedgerEntry::ThoughtTranslation { seen, payload } => {
                if !self.piece(seen.serial).is_some_and(|p| {
                    p.unit_key == seen.unit_key
                        && p.piece_index == seen.piece_index
                        && p.outcome == Some(PieceOutcome::Posted(seen.msg_id))
                }) || payload.is_empty()
                {
                    self.violate("invalid thought translation".into());
                }
            }
            LedgerEntry::ToolCard { entry } => tool_cards::apply(self, *entry),
            LedgerEntry::InputNotice { entry } => {
                input_notices::settlement::apply(self, at, *entry);
            }
            LedgerEntry::ToolImage => {}
            LedgerEntry::OperatorResume {
                rejected_serial,
                approval_id,
                operator,
                reason,
                at,
            } => {
                if self.approvals.contains_key(&rejected_serial) {
                    tracing::warn!(
                        rejected_serial,
                        "[tui_o] duplicate approval ignored; first record stands"
                    );
                } else if !self.can_resume(rejected_serial)
                    || approval_id.is_nil()
                    || operator.trim().is_empty()
                    || reason.trim().is_empty()
                {
                    tracing::warn!(
                        rejected_serial,
                        "[tui_o] invalid approval ignored; no sending authority"
                    );
                } else {
                    self.approvals.insert(
                        rejected_serial,
                        ResumeApproval {
                            rejected_serial,
                            approval_id,
                            operator,
                            reason,
                            at,
                            consumed_serial: None,
                        },
                    );
                }
            }
            LedgerEntry::ReplyTo { serial, anchor } => self.replay_reply_to(serial, anchor),
            LedgerEntry::OutputOrigin { serial, artifact } => {
                if serial != self.next_serial || self.open_serial.is_some() {
                    self.violate("output origin must precede its own prepared serial".into());
                } else {
                    let origins = &mut self.output_origins;
                    if origins.last().is_some_and(|(id, _)| *id == serial) {
                        origins.pop();
                    }
                    let shared = match origins.last() {
                        Some((_, previous)) if **previous == artifact => Arc::clone(previous),
                        _ => Arc::new(artifact),
                    };
                    origins.push((serial, shared));
                }
            }
            LedgerEntry::Prepared {
                tool_card_members,
                serial,
                unit_key,
                piece_index,
                payload,
                anchor_id,
                epoch,
                nonce,
                local_retry,
                notice_origin,
                summary,
                reply_to,
            } => {
                self.tool_cards.settle_membership(&unit_key);
                self.note_unit(&unit_key);
                if serial != self.next_serial || self.open_serial.is_some() {
                    self.violate(format!("prepared serial {serial} out of order"));
                } else if anchor_id != self.anchor {
                    self.violate(format!(
                        "serial {serial} prepared against anchor {anchor_id}"
                    ));
                }
                if let Some(LocalRetryMark::Attempt { root_serial }) = local_retry.as_ref() {
                    let valid = self.latest_piece(&unit_key, piece_index).is_some_and(
                        |(previous, piece)| {
                            piece.next_send(previous) == local_retry
                                && piece.payload == payload
                                && piece.notice_origin == notice_origin
                                && piece.summary == summary
                        },
                    );
                    if !valid {
                        self.violate(format!(
                            "invalid local retry {serial} for root {root_serial}"
                        ));
                    }
                }
                self.settle_reply(serial, reply_to);
                self.next_serial = self.next_serial.max(serial.saturating_add(1));
                self.open_serial = Some(serial);
                for (&rejected, approval) in &mut self.approvals {
                    if approval.consumed_serial.is_none()
                        && self.pieces.get(&rejected).is_some_and(|piece| {
                            piece.unit_key == unit_key && piece.piece_index == piece_index
                        })
                    {
                        approval.consumed_serial = Some(serial);
                    }
                }
                let piece = PieceRecord {
                    unit_key,
                    piece_index,
                    posted_payload_nonblank,
                    posted_payload_thinking,
                    anchor_id,
                    epoch,
                    outcome: None,
                    details: Arc::new(PieceDetails {
                        prepared_at: at,
                        outcome_at: None,
                        tool_card_members,
                        payload,
                        nonce,
                        local_retry,
                        notice_origin,
                        summary,
                        retry_at: None,
                    }),
                };
                self.index_prepared(serial, piece);
            }
            LedgerEntry::Posted {
                serial,
                msg_id,
                settled_coord,
                ..
            } => {
                if msg_id > self.anchor {
                    self.anchor = msg_id;
                } else if !self.reordered_post(msg_id) {
                    self.violate(format!("serial {serial} posted {msg_id} behind the anchor"));
                }
                self.posted.insert(msg_id);
                self.resolve(serial, PieceOutcome::Posted(msg_id), at);
                tool_cards::posted(self, serial);
                self.remember_replay(settled_coord);
            }
            LedgerEntry::Rejected { serial, status } => {
                self.resolve(serial, PieceOutcome::Rejected(status), at)
            }
            LedgerEntry::NotFound { serial } => self.resolve(serial, PieceOutcome::NotFound, at),
            LedgerEntry::NotSent { serial, retry_at } => {
                if let Some(piece) = self.pieces.get_mut(&serial) {
                    piece.retry_at = retry_at;
                }
                self.resolve(serial, PieceOutcome::NotSent, at);
            }
            LedgerEntry::Ambiguous { serial, candidates } => {
                self.resolve(serial, PieceOutcome::Ambiguous(Box::new(candidates)), at)
            }
            LedgerEntry::Unresolved { serial, reason } => {
                self.resolve(serial, PieceOutcome::Unresolved(Box::new(reason)), at)
            }
            LedgerEntry::Excluded {
                unit_key,
                reason,
                settled_coord,
            } => {
                if reason == "tool_card_empty"
                    || (matches!(
                        reason.as_str(),
                        exclusion_reason::STALE_BACKLOG | exclusion_reason::OUTPUT_EXPIRED
                    ) && unit_key.card_last_member().is_some())
                {
                    self.tool_cards.settle_membership(&unit_key);
                    tool_cards::excluded(self, &unit_key);
                }
                self.note_unit(&unit_key);
                self.record_exclusion(
                    unit_key,
                    exclusion_reason::ExclusionReason::from_owned(reason),
                );
                self.remember_replay(settled_coord);
            }
            LedgerEntry::SpoolGc {
                source,
                segment_start,
                through,
            } => {
                let spans = self.gc.entry(source).or_default();
                let joins = spans.last().is_none_or(|&(_, last)| last == segment_start);
                spans.push((segment_start, through));
                if !joins || through <= segment_start {
                    self.violate(format!(
                        "SpoolGc {segment_start}..{through} breaks the GC chain"
                    ));
                }
            }
            LedgerEntry::BoundaryResolved {
                source,
                from,
                evidence,
                ..
            } => {
                self.resolved.entry(source).or_insert((from, evidence));
            }
        }
    }
}

pub(super) fn create_empty(path: &Path) -> Result<(), StoreError> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file.sync_all()?,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if std::fs::metadata(path)?.len() != 0 {
                return Err(damage("ledger has entries before init"));
            }
        }
        Err(error) => return Err(error.into()),
    }
    Ok(fsync_parent_dir(path)?)
}

#[cfg(any(test, feature = "test-support"))]
#[path = "ledger/confirmed_post_test_support.rs"]
mod confirmed_post_test_support;
#[cfg(any(test, feature = "test-support"))]
pub use confirmed_post_test_support::confirmed_post;

pub fn append(path: &Path, at: DateTime<Utc>, entry: &LedgerEntry) -> Result<(), StoreError> {
    Ok(super::durable::append_synced(path, &line(at, entry)?)?)
}

pub(super) fn append_to(
    file: &mut File,
    at: DateTime<Utc>,
    entry: &LedgerEntry,
) -> Result<(), StoreError> {
    file.write_all(&line(at, entry)?)?;
    Ok(file.sync_data()?)
}

fn line(at: DateTime<Utc>, entry: &LedgerEntry) -> Result<Vec<u8>, StoreError> {
    let mut line = serde_json::to_vec(&LedgerLine { at, entry })?;
    line.push(b'\n');
    Ok(line)
}

impl super::OStore {
    pub fn command_name(&self, channel: u64, call: &str) -> Option<String> {
        use tool_cards::CardEntry;
        let ledger = File::open(self.channel_dir(channel).join(super::LEDGER_FILE)).ok()?;
        let mut calls = BTreeMap::new();
        let lines = BufReader::new(ledger).lines().map_while(Result::ok);
        for line in lines.filter(|line| line.contains("\"tool_card\"")) {
            let entry = serde_json::from_str::<LedgerLine>(&line).map(|line| line.entry);
            let Ok(LedgerEntry::ToolCard { entry }) = entry else {
                continue;
            };
            let stored: Vec<_> = match *entry {
                CardEntry::Closed { rows } => rows.into_iter().map(|row| row.meta).collect(),
                CardEntry::Repl { inner, .. } => inner.into_iter().map(|meta| *meta).collect(),
                CardEntry::Edited { .. } => continue,
            };
            calls.extend(stored.into_iter().map(|meta| (meta.id.clone(), meta)));
        }
        let call = calls.get(call)?;
        let own = call.summary.as_ref().filter(|_| call.described);
        let parent = call.repl_parent.as_ref().and_then(|id| calls.get(id));
        let named = own.or(parent.unwrap_or(call).repl_summary.as_ref());
        named.cloned()
    }
}

pub(super) fn read_only(file: &mut File, initial_anchor: u64) -> Result<LedgerState, StoreError> {
    let mut state = LedgerState::starting_at(initial_anchor);
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut offset = 0;
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(state);
        }
        if line.last() != Some(&b'\n') {
            return Err(StoreError::Rejected(
                "unfinished ledger entry; start the writer to recover it".into(),
            ));
        }
        let parsed: LedgerLine = serde_json::from_slice(&line)
            .map_err(|error| damage(format!("ledger byte {offset}: {error}")))?;
        state.apply(parsed.at, parsed.entry);
        offset += read;
    }
}

#[cfg(test)]
#[path = "operator_resume_ledger_tests.rs"]
mod operator_resume_tests;

pub(super) fn resolution(file: &mut File, source: &SourceId) -> Result<Option<u64>, StoreError> {
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.last().is_some_and(|byte| *byte != b'\n') {
        let detail = "the ledger ends in an unfinished entry; start the writer to recover it";
        return Err(StoreError::Rejected(detail.into()));
    }
    for line in bytes.split(|byte| *byte == b'\n') {
        if let Ok(LedgerLine {
            entry: LedgerEntry::BoundaryResolved {
                source: s, from, ..
            },
            ..
        }) = serde_json::from_slice(line)
            && s == *source
        {
            return Ok(Some(from));
        }
    }
    Ok(None)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsent {
    serial: u64,
    entry: LedgerEntry,
}

impl Unsent {
    pub(crate) fn new(entry: LedgerEntry) -> Option<Self> {
        match entry {
            LedgerEntry::Prepared { serial, .. } => Some(Self { serial, entry }),
            _ => None,
        }
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }
}

pub fn recover(path: &Path, initial_anchor: u64) -> Result<LedgerState, StoreError> {
    recover_with_tail(path, initial_anchor, || {})
}

pub(super) fn recover_withdrawing(
    path: &Path,
    initial_anchor: u64,
    unsent: Option<&Unsent>,
) -> Result<(LedgerState, bool), StoreError> {
    replay::run(path, initial_anchor, unsent, || {})
}

fn withdrawable(state: &LedgerState, entry: &LedgerEntry, unsent: Option<&Unsent>) -> bool {
    let next =
        matches!(entry, LedgerEntry::Prepared { serial, .. } if *serial == state.next_serial);
    unsent.is_some_and(|unsent| unsent.entry == *entry) && next && state.open_serial.is_none()
}

fn recover_with_tail(
    path: &Path,
    initial_anchor: u64,
    before_truncate: impl FnMut(),
) -> Result<LedgerState, StoreError> {
    replay::run(path, initial_anchor, None, before_truncate).map(|(state, _)| state)
}

#[cfg(test)]
#[path = "local_retry_ledger_tests.rs"]
mod local_retry_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_o::shadow::{ShadowProvider, UnitKind};

    #[test]
    fn i7441d5_post_confirmation_preserves_both_ledger_format_directions() {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "snake_case")]
        enum OldEntry {
            Posted { serial: u64, msg_id: u64 },
        }
        #[derive(Deserialize)]
        struct OldLine {
            at: DateTime<Utc>,
            entry: OldEntry,
        }
        let at = Utc::now();
        let prepared = prepared(0, 10);
        let mut state = LedgerState::starting_at(10);
        state.apply(at, prepared);
        let confirmation = PostConfirmation::new(0, state.piece(0).unwrap(), 20, 42);
        let coord = SettledCoord::new(
            SourceId {
                session_id: "test".into(),
                path: "source.jsonl".into(),
                dev: 1,
                ino: 2,
            },
            10..20,
        );
        let new = line(
            at,
            &LedgerEntry::Posted {
                serial: 0,
                msg_id: 20,
                tool_card_members: Vec::new(),
                confirmation: Some(Box::new(confirmation)),
                settled_coord: Some(coord.clone()),
            },
        )
        .unwrap();
        let old: OldLine =
            serde_json::from_slice(&new).expect("the old Posted reader ignores the added field");
        let roundtrip: LedgerLine = serde_json::from_slice(&new).unwrap();
        assert!(matches!(
            roundtrip.entry,
            LedgerEntry::Posted {
                settled_coord: Some(decoded),
                ..
            } if decoded == coord
        ));
        assert_eq!(old.at, at);
        assert!(matches!(
            old.entry,
            OldEntry::Posted {
                serial: 0,
                msg_id: 20
            }
        ));
        let legacy =
            serde_json::json!({"at": at, "entry": {"type": "posted", "serial": 0, "msg_id": 20}});
        let new: LedgerLine = serde_json::from_value(legacy).unwrap();
        assert!(matches!(
            new.entry,
            LedgerEntry::Posted {
                confirmation: None,
                settled_coord: None,
                ..
            }
        ));
        let legacy = line(at, &new.entry).unwrap();
        assert!(
            !std::str::from_utf8(&legacy)
                .unwrap()
                .contains("confirmation")
        );
    }

    fn prepared(serial: u64, anchor_id: u64) -> LedgerEntry {
        let (provider, kind) = (ShadowProvider::Codex, UnitKind::Body);
        let unit_key = UnitKey {
            channel_id: 1,
            provider,
            native_key: format!("r{serial}"),
            kind,
        };
        LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            nonce: None,
            local_retry: None,
            summary: None,
            notice_origin: None,
            serial,
            unit_key,
            piece_index: 0,
            payload: "x".into(),
            anchor_id,
            epoch: 1,
        }
    }

    fn replay(entries: Vec<LedgerEntry>) -> LedgerState {
        let mut state = LedgerState::starting_at(10);
        entries
            .into_iter()
            .for_each(|entry| state.apply(Utc::now(), entry));
        state
    }

    #[test]
    fn replay_flags_the_ownership_invariant_breaks_that_pause_a_channel() {
        use LedgerEntry::{Ambiguous, NotFound, Posted};
        let clean = replay(vec![
            prepared(0, 10),
            Posted {
                serial: 0,
                msg_id: 20,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            },
            prepared(1, 20),
            Ambiguous {
                serial: 1,
                candidates: vec![30, 31],
            },
            prepared(2, 20),
            NotFound { serial: 2 },
        ]);
        assert_eq!(
            (clean.violation(), clean.anchor(), clean.next_serial()),
            (None, 20, 3)
        );
        let breaks = [
            vec![
                prepared(0, 10),
                Posted {
                    serial: 0,
                    msg_id: 20,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
                Posted {
                    serial: 0,
                    msg_id: 21,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
            ],
            vec![
                prepared(0, 10),
                Posted {
                    serial: 0,
                    msg_id: 9,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
            ],
            vec![prepared(0, 10), prepared(1, 10)],
            vec![prepared(1, 10)],
            vec![prepared(0, 5)],
            vec![NotFound { serial: 4 }],
        ];
        for entries in breaks {
            let state = replay(entries.clone());
            assert!(state.violation().is_some(), "no violation for {entries:?}");
        }
    }

    #[test]
    fn a_post_minted_slightly_behind_the_anchor_is_kept_without_a_violation() {
        use LedgerEntry::Posted;
        let (first, reordered) = (1_630_000_001_730_093_119, 1_630_000_000_002_035_816);
        let state = replay(vec![
            prepared(0, 10),
            Posted {
                serial: 0,
                msg_id: first,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            },
            prepared(1, first),
            Posted {
                serial: 1,
                msg_id: reordered,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            },
            prepared(2, first),
        ]);
        assert_eq!((state.violation(), state.anchor()), (None, first));
        let far = first - ((POST_ORDER_SKEW_MS + 1_000) << 22);
        for behind in [far, reordered, first, 9] {
            let state = replay(vec![
                prepared(0, 10),
                Posted {
                    serial: 0,
                    msg_id: first,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
                prepared(1, first),
                Posted {
                    serial: 1,
                    msg_id: reordered,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
                prepared(2, first),
                Posted {
                    serial: 2,
                    msg_id: behind,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                    settled_coord: None,
                },
            ]);
            assert!(state.violation().is_some(), "no violation for {behind}");
        }
    }

    #[test]
    fn i8385_large_ledger_replays_lookups_and_blocks_only_rejected_answers() {
        use LedgerEntry::{Excluded, NotFound, NotSent, Posted, Rejected};
        let unit = |n: u64| UnitKey {
            channel_id: 1 + n % 3,
            provider: ShadowProvider::Codex,
            native_key: format!("unit-{n}"),
            kind: [UnitKind::Body, UnitKind::Tool][n as usize % 2],
        };
        let (mut entries, mut anchor) = (Vec::new(), 10);
        let mut latest = HashMap::new();
        let mut excluded = HashMap::new();
        for serial in 0..6_000u64 {
            let mut entry = prepared(serial, anchor);
            if let LedgerEntry::Prepared { unit_key, .. } = &mut entry {
                *unit_key = unit(serial % 4_000);
            }
            entries.push(entry);
            latest.insert(unit(serial % 4_000), serial);
            entries.push(match serial % 4 {
                0 => {
                    anchor += 1;
                    Posted {
                        serial,
                        msg_id: anchor,
                        tool_card_members: Vec::new(),
                        confirmation: None,
                        settled_coord: None,
                    }
                }
                1 => Rejected {
                    serial,
                    status: 403,
                },
                2 => NotFound { serial },
                _ => NotSent {
                    serial,
                    retry_at: None,
                },
            });
            if serial % 5 == 0 {
                let reason = [exclusion_reason::TOOL_CALL_CARD, "turn_summary_open"]
                    [serial as usize % 2]
                    .to_owned();
                excluded.insert(unit(serial % 4_000), reason.clone());
                entries.push(Excluded {
                    unit_key: unit(serial % 4_000),
                    reason,
                    settled_coord: None,
                });
            }
        }
        let at = Utc::now();
        let mut state = LedgerState::starting_at(10);
        entries
            .iter()
            .for_each(|entry| state.apply(at, entry.clone()));
        assert_eq!(state.violation(), None);

        for n in 0..4_100 {
            let key = unit(n);
            let serial = state.latest_piece(&key, 0).map(|(serial, piece)| {
                assert_eq!(piece.unit_key, key);
                serial
            });
            assert_eq!(serial, latest.get(&key).copied(), "{key:?}");
            assert_eq!(state.latest_piece(&key, 1), None);
            assert_eq!(state.excluded(&key), excluded.get(&key).map(String::as_str));
        }
        assert_eq!(state.blocked(), None);
        for entry in [
            prepared(6_000, anchor),
            Rejected {
                serial: 6_000,
                status: 403,
            },
        ] {
            state.apply(at, entry.clone());
            entries.push(entry);
        }
        assert_eq!(state.violation(), None);
        assert_eq!(state.blocked(), Some((6_000, 403)));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger");
        let bytes: Vec<u8> = entries.iter().flat_map(|e| line(at, e).unwrap()).collect();
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            recover(&path, 10).unwrap(),
            state,
            "restart replay is unchanged"
        );
    }

    fn written(dir: &Path, name: &str, entries: &[LedgerEntry]) -> (std::path::PathBuf, u64) {
        let path = dir.join(name);
        create_empty(&path).unwrap();
        for entry in entries {
            append(&path, Utc::now(), entry).unwrap();
        }
        let len = std::fs::metadata(&path).unwrap().len();
        (path, len)
    }

    #[test]
    fn recovery_withdraws_only_a_whole_last_prepared_its_evidence_names() {
        use LedgerEntry::{Excluded, Posted};
        let dir = tempfile::tempdir().unwrap();
        let len = |path: &Path| std::fs::metadata(path).unwrap().len();
        let unsent = |entry: &LedgerEntry| Unsent::new(entry.clone()).unwrap();
        let (posted, next) = (
            Posted {
                serial: 0,
                msg_id: 20,
                tool_card_members: Vec::new(),
                confirmation: None,
                settled_coord: None,
            },
            prepared(1, 20),
        );
        let settled = [prepared(0, 10), posted.clone()];

        let (path, before) = written(dir.path(), "named", &settled);
        append(&path, Utc::now(), &next).unwrap();
        let (state, withdrew) = recover_withdrawing(&path, 10, Some(&unsent(&next))).unwrap();
        assert!(withdrew, "the named last Prepared is taken back");
        assert_eq!(len(&path), before, "only its own line is cut");
        assert_eq!(state, recover(&path, 10).unwrap());
        assert_eq!((state.next_serial(), state.unresolved()), (1, None));

        let mut other_epoch = next.clone();
        if let LedgerEntry::Prepared { epoch, .. } = &mut other_epoch {
            *epoch += 1;
        }
        let excluded = Excluded {
            unit_key: match &next {
                LedgerEntry::Prepared { unit_key, .. } => unit_key.clone(),
                _ => unreachable!(),
            },
            reason: "later".into(),
            settled_coord: None,
        };
        let (open, open_next) = (prepared(0, 10), prepared(1, 10));
        let kept: [(&str, Vec<LedgerEntry>, &[u8], LedgerEntry); 6] = [
            ("another epoch", vec![next.clone()], b"", other_epoch),
            (
                "a later line",
                vec![next.clone(), excluded],
                b"",
                next.clone(),
            ),
            (
                "an unfinished tail",
                vec![next.clone()],
                br#"{"at""#,
                next.clone(),
            ),
            (
                "another piece named",
                vec![next.clone()],
                b"",
                prepared(9, 20),
            ),
            (
                "a serial behind",
                vec![prepared(0, 10)],
                b"",
                prepared(0, 10),
            ),
            (
                "an open piece before",
                vec![open_next.clone()],
                b"",
                open_next,
            ),
        ];
        for (case, last, tail, evidence) in kept {
            let base = match case {
                "an open piece before" => vec![open.clone()],
                _ => settled.to_vec(),
            };
            let (path, _) = written(dir.path(), case, &[base, last].concat());
            super::super::durable::append_synced(&path, tail).unwrap();
            let complete = len(&path) - tail.len() as u64;
            let (state, withdrew) =
                recover_withdrawing(&path, 10, Some(&unsent(&evidence))).unwrap();
            assert!(!withdrew, "{case}: nothing is taken back");
            assert_eq!(
                len(&path),
                complete,
                "{case}: only an unfinished tail is cut"
            );
            assert_eq!(state, recover(&path, 10).unwrap(), "{case}");
        }
    }
}

#[cfg(test)]
#[path = "ledger_lock_tests.rs"]
mod lock_tests;
