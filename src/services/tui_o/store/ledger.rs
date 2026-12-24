//! Delivery ledger: every piece O prepares and what became of it, appended and fsynced per entry.
//! Replay rebuilds the anchor and outcomes; an ownership-invariant break is kept as a violation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::ops::Range;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use self::{exclusions::Exclusions, input_notices::NoticeOrigin};
use super::rotation::BoundaryEvidence;
use super::{StoreError, damage};
use crate::domain::file_sync::fsync_parent_dir;
use crate::services::tui_o::shadow::{SourceId, UnitKey};

mod byte_estimates;
pub(in crate::services::tui_o) use byte_estimates::LedgerBytes;
pub(in crate::services::tui_o) mod exclusion_reason;
mod exclusions;
pub mod input_notices;
mod piece;
pub use piece::PieceRecord;
mod replay;
mod reply_to;
pub(in crate::services::tui_o) mod settlement;
pub(in crate::services::tui_o) use settlement::SettledCoord;
// Test seams for the ledger notice tests mounted in the discord-layer test host.
#[cfg(any(test, feature = "test-support"))]
mod test_access;
#[cfg(any(test, feature = "test-support"))]
pub use test_access::{append_for_test, prepared_payloads_for_test, recover_for_test};
pub(in crate::services::tui_o) mod tool_cards;
pub mod tool_images;
#[cfg(test)]
mod tool_images_tests;

/// Discord ids minted on different API nodes can trail creation order by about a second.
const POST_ORDER_SKEW_MS: u64 = 30_000;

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
    /// Tool-image turn spans and obligations; see `tool_images`.
    ToolImage {
        entry: Box<tool_images::ImageEntry>,
    },
    OperatorResume {
        rejected_serial: u64,
        approval_id: uuid::Uuid,
        operator: String,
        reason: String,
        at: DateTime<Utc>,
    },
    /// Written before the POST; `epoch` is the gateway ownership the POST was admitted under.
    OutputOrigin {
        serial: u64,
        artifact: crate::services::cluster::intake_router_hook::owner_record::output::Artifact,
    },
    /// Written for older readers beside `Prepared.reply_to`: the next serial replies to `anchor`.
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
        /// The serial's own reply, `Some(None)` for none; `None` when written before the field.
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
    /// Re-post was certainly not sent; closes Prepared without any history finding.
    NotSent {
        serial: u64,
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
    /// Logged before a spool segment is deleted; `through` is the new retained start.
    SpoolGc {
        source: SourceId,
        segment_start: u64,
        through: u64,
    },
    /// An operator's start for a pending source; `excluded_range` is never posted. The writer
    /// moves the boundary to `Owed { from }` only once this entry is durable.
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

/// A matching POST response, bound to the Prepared piece in the same durable Posted line.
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

    pub(crate) fn matches(&self, serial: u64, piece: &PieceRecord, bot_id: u64) -> bool {
        self.bot_id == bot_id && self.matches_piece(serial, piece)
    }

    pub(crate) fn matches_piece(&self, serial: u64, piece: &PieceRecord) -> bool {
        self.version == 1
            && self.serial == serial
            && self.unit_key == piece.unit_key
            && self.piece_index == piece.piece_index
            && self.msg_id != 0
            && piece.outcome == Some(PieceOutcome::Posted(self.msg_id))
            && self.bot_id != 0
            && self.payload_sha256 == hex::encode(Sha256::digest(piece.payload.as_bytes()))
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct LedgerLine {
    pub(super) at: DateTime<Utc>,
    pub(super) entry: LedgerEntry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PieceOutcome {
    Posted(u64),
    Rejected(u16),
    NotFound,
    NotSent,
    Ambiguous(Vec<u64>),
    Unresolved(String),
}

/// The UUID follows the approval across homes; `(channel, rejected_serial)` is local audit identity.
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
    /// `piece` lookups on this thread, for the retry-selection cost test.
    pub static PIECE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// `UnitKey` copies made to look up a latest piece, for the hot-path lookup test.
    static LATEST_KEY_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Replayed ledger. `anchor` moves only on Posted; the first invariant break pauses the channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LedgerState {
    anchor: u64,
    /// The initial anchor: no post of this writer can precede it.
    floor: u64,
    posted: HashSet<u64>,
    next_serial: u64,
    open_serial: Option<u64>,
    pieces: BTreeMap<u64, PieceRecord>,
    budget_roots: BTreeSet<u64>,
    output_origins:
        BTreeMap<u64, crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    reply_tos: BTreeMap<u64, u64>,
    latest: HashMap<(UnitKey, u32), u64>,
    /// `latest` by key fingerprint, so a hot-path lookup copies no `UnitKey`.
    latest_probe: HashMap<u64, u64>,
    excluded: Exclusions,
    settled_replay: HashMap<SourceId, Box<settlement::SettledReplayProof>>,
    gc: HashMap<SourceId, Vec<(u64, u64)>>,
    resolved: HashMap<SourceId, (u64, Option<Box<BoundaryEvidence>>)>,
    violation: Option<String>,
    approvals: BTreeMap<u64, ResumeApproval>,
    input_notices: input_notices::NoticeState,
    tool_images: tool_images::ImageState,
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
            self.settled_replay.insert(source, proof);
        }
    }

    fn starting_at(initial_anchor: u64) -> Self {
        Self {
            anchor: initial_anchor,
            floor: initial_anchor,
            ..Self::default()
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn output_origin_for_test(
        &self,
        serial: u64,
    ) -> Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact> {
        self.output_origin(serial)
    }

    pub(crate) fn output_origin(
        &self,
        serial: u64,
    ) -> Option<&crate::services::cluster::intake_router_hook::owner_record::output::Artifact> {
        self.output_origins.get(&serial)
    }

    pub fn anchor(&self) -> u64 {
        self.anchor
    }

    pub fn next_serial(&self) -> u64 {
        self.next_serial
    }

    pub fn input_notices(&self) -> &input_notices::NoticeState {
        &self.input_notices
    }

    pub(crate) fn tool_images(&self) -> &tool_images::ImageState {
        &self.tool_images
    }

    /// The piece prepared without a recorded result; at most one exists while the invariant holds.
    pub fn unresolved(&self) -> Option<(u64, &PieceRecord)> {
        let serial = self.open_serial?;
        self.pieces.get(&serial).map(|piece| (serial, piece))
    }

    pub fn piece(&self, serial: u64) -> Option<&PieceRecord> {
        #[cfg(any(test, feature = "test-support"))]
        PIECE_READS.with(|reads| reads.set(reads.get() + 1));
        self.pieces.get(&serial)
    }

    pub(crate) fn budget_roots(&self, from: u64) -> impl Iterator<Item = u64> + '_ {
        self.budget_roots.range(from..).copied()
    }

    /// Latest attempt for one piece of a unit.
    pub fn latest_piece(
        &self,
        unit_key: &UnitKey,
        piece_index: u32,
    ) -> Option<(u64, &PieceRecord)> {
        let serial = *self
            .latest_probe
            .get(&latest_fingerprint(unit_key, piece_index))?;
        if let Some(piece) = self.pieces.get(&serial)
            && piece.piece_index == piece_index
            && piece.unit_key == *unit_key
        {
            return Some((serial, piece));
        }
        // A fingerprint collision: the exact map still answers.
        #[cfg(any(test, feature = "test-support"))]
        LATEST_KEY_CLONES.with(|clones| clones.set(clones.get() + 1));
        let serial = *self.latest.get(&(unit_key.clone(), piece_index))?;
        self.pieces.get(&serial).map(|piece| (serial, piece))
    }

    pub fn excluded(&self, unit_key: &UnitKey) -> Option<&str> {
        self.excluded.get(unit_key.into())
    }

    pub fn approval(&self, rejected_serial: u64) -> Option<&ResumeApproval> {
        self.approvals.get(&rejected_serial)
    }

    pub fn disposition(&self, key: &UnitKey, index: u32) -> PieceDisposition {
        let Some((serial, piece)) = self.latest_piece(key, index) else {
            return PieceDisposition::Fresh;
        };
        match piece.outcome {
            Some(PieceOutcome::Rejected(_)) if self.excluded(key) == Some(CLEAR_REJECTED) => {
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
            Some(_) => PieceDisposition::Settled,
        }
    }

    pub(super) fn delivered(&self, key: &UnitKey, index: u32) -> bool {
        (self.excluded(key).is_some() && !self.tool_cards.awaits_card(key))
            || self
                .latest_piece(key, index)
                .is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_))))
    }

    pub(super) fn foreign_posts_settled(&self, channel: u64) -> bool {
        let posted = |key: &UnitKey, index| key.channel_id == channel && self.delivered(key, index);
        self.violation().is_none()
            && self.unresolved().is_none()
            && self.latest.keys().all(|(key, index)| posted(key, *index))
            && self.tool_cards().all(|(key, _)| posted(key, 0))
            && self.tool_images.delivery_keys().all(|key| posted(&key, 0))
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

    /// Unconsumed approvals and their still-open first attempts belong in the ordinary owed queue.
    pub fn resume_pieces(&self) -> impl Iterator<Item = (u64, &PieceRecord)> {
        self.approvals.iter().filter_map(|(&rejected, approval)| {
            let original = self.piece(rejected)?;
            let (serial, latest) = self.latest_piece(&original.unit_key, original.piece_index)?;
            if self.excluded(&original.unit_key).is_some() {
                return None;
            }
            let pending = matches!(self.disposition(&original.unit_key, original.piece_index),
                PieceDisposition::Authorized { rejected_serial } if rejected_serial == rejected);
            let open = approval.consumed_serial == Some(serial) && latest.outcome.is_none();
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

    /// Logged GC spans `(segment_start, through)` in order; each starts where the previous ended.
    pub fn gc_segments(&self, source: &SourceId) -> &[(u64, u64)] {
        self.gc.get(source).map_or(&[], Vec::as_slice)
    }

    /// The start an operator resolved for a pending source; the first entry stands.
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

    /// Ownership evidence that pauses the channel: a serial out of order, two open pieces,
    /// anchor regression, or a result after Posted.
    pub fn violation(&self) -> Option<&str> {
        self.violation.as_deref()
    }

    fn violate(&mut self, detail: String) {
        self.violation.get_or_insert(detail);
    }

    /// A new post whose id Discord minted slightly behind the latest one.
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
            LedgerEntry::ToolImage { entry } => tool_images::apply(self, *entry),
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
                if serial != self.next_serial
                    || self.open_serial.is_some()
                    || self
                        .output_origins
                        .get(&serial)
                        .is_some_and(|old| old != &artifact)
                {
                    self.violate("output origin cannot replace an existing artifact".into());
                } else {
                    self.output_origins.entry(serial).or_insert(artifact);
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
                reply_to,
            } => {
                self.tool_cards.settle_membership(&unit_key);
                if serial != self.next_serial || self.open_serial.is_some() {
                    self.violate(format!("prepared serial {serial} out of order"));
                } else if anchor_id != self.anchor {
                    self.violate(format!(
                        "serial {serial} prepared against anchor {anchor_id}"
                    ));
                }
                if let Some(LocalRetryMark::Attempt { root_serial }) = local_retry.as_ref() {
                    let valid = *root_serial < serial
                        && self.piece(*root_serial).is_some_and(|root| {
                            root.local_retry == Some(LocalRetryMark::Budget)
                                && root.outcome == Some(PieceOutcome::NotFound)
                                && root.unit_key == unit_key
                                && root.piece_index == piece_index
                                && root.payload == payload
                                && root.notice_origin == notice_origin
                        })
                        && self.latest_piece(&unit_key, piece_index).map(|(s, _)| s)
                            == Some(*root_serial)
                        && !self.pieces.values().any(|piece| {
                            piece.local_retry
                                == Some(LocalRetryMark::Attempt {
                                    root_serial: *root_serial,
                                })
                        });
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
                self.index_prepared(serial, &unit_key, piece_index);
                let piece = PieceRecord {
                    tool_card_members,
                    unit_key,
                    piece_index,
                    payload,
                    posted_payload_nonblank,
                    posted_payload_thinking,
                    anchor_id,
                    epoch,
                    prepared_at: at,
                    outcome: None,
                    nonce,
                    local_retry,
                    notice_origin,
                    outcome_at: None,
                };
                self.pieces.insert(serial, piece);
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
            LedgerEntry::NotSent { serial } => self.resolve(serial, PieceOutcome::NotSent, at),
            LedgerEntry::Ambiguous { serial, candidates } => {
                self.resolve(serial, PieceOutcome::Ambiguous(candidates), at)
            }
            LedgerEntry::Unresolved { serial, reason } => {
                self.resolve(serial, PieceOutcome::Unresolved(reason), at)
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
                if reason == exclusion_reason::TOOL_CALL_CARD && self.excluded(&unit_key).is_none()
                {
                    self.tool_cards.observe_member(&unit_key);
                }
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

    fn resolve(&mut self, serial: u64, outcome: PieceOutcome, at: DateTime<Utc>) {
        let Some(piece) = self.pieces.get_mut(&serial) else {
            return self.violate(format!("result for unprepared serial {serial}"));
        };
        if matches!(piece.outcome, Some(PieceOutcome::Posted(_))) {
            return self.violate(format!("serial {serial} has a result after Posted"));
        }
        if let PieceOutcome::Posted(_) = outcome {
            piece.release_posted_payload();
        }
        piece.outcome = Some(outcome);
        piece.outcome_at = Some(at);
        self.index_resolved(serial);
        if self.open_serial == Some(serial) {
            self.open_serial = None;
        }
    }
}

/// Fixed-key hash of one piece's identity; the newest Prepared under it wins its slot.
fn latest_fingerprint(unit_key: &UnitKey, piece_index: u32) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (unit_key, piece_index).hash(&mut hasher);
    hasher.finish()
}

/// Creates the empty ledger before `init`; an existing one must still be empty then.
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
    // Same JSON as `LedgerLine`, serialized by reference instead of cloning the entry.
    #[derive(Serialize)]
    struct LineRef<'a> {
        at: DateTime<Utc>,
        entry: &'a LedgerEntry,
    }
    let mut line = serde_json::to_vec(&LineRef { at, entry })?;
    line.push(b'\n');
    Ok(line)
}

/// Operator snapshots use the same reducer without sweeping, cutting a tail or withdrawing a POST.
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

/// The `from` of a durable `BoundaryResolved` for `source`, read without recovering the ledger.
/// An unfinished last line is refused: a line appended after it would become mid-file damage.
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

/// A `Prepared` whose append returned an error before its POST was created, so nothing posted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsent {
    serial: u64,
    entry: LedgerEntry,
}

impl Unsent {
    /// Only a `Prepared` can be unsent.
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

/// Replays the ledger from `initial_anchor`; an unfinished last line is cut, any other bad line is damage.
pub fn recover(path: &Path, initial_anchor: u64) -> Result<LedgerState, StoreError> {
    recover_with_tail(path, initial_anchor, || {})
}

/// Recovers as `recover` does, and also cuts `unsent` when it is the whole last line and the
/// next piece to prepare; returns whether it was cut.
pub(super) fn recover_withdrawing(
    path: &Path,
    initial_anchor: u64,
    unsent: Option<&Unsent>,
) -> Result<(LedgerState, bool), StoreError> {
    replay::run(path, initial_anchor, unsent, || {})
}

/// The last complete line is the one `unsent` names and nothing it follows is still open.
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

    /// Discord minted the second post's id 0.4 s behind the first one's (10-26, live channel).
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

    /// The writer rescans every piece's exclusion and latest attempt each tick; over a
    /// large ledger those lookups must copy no key and answer as the replayed history does.
    #[test]
    fn i8385_large_ledger_lookups_copy_no_key_and_match_replay() {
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
                _ => NotSent { serial },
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

        LATEST_KEY_CLONES.with(|clones| clones.set(0));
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
        assert_eq!(state.blocked(), Some((4_001, 403)));
        assert_eq!(LATEST_KEY_CLONES.with(std::cell::Cell::get), 0);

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

    /// A ledger file holding `entries`, and its length then.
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
