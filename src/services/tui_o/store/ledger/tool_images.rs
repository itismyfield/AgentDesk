//! Tool-image ledger entries: native turn spans and image obligations, replayed with the rest
//! of the ledger. No production path appends them yet.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{LedgerState, PieceOutcome};
use crate::services::tui_o::shadow::{SourceId, UnitKey, UnitKeyRef, UnitKind};

impl LedgerState {
    /// A result already committed by the writer may have been committed before uploads existed.
    pub(crate) fn tool_result_keys(&self) -> HashSet<String> {
        self.excluded
            .keys()
            .filter(|key| key.kind == UnitKind::ToolResult)
            .map(|key| key.native_key.to_owned())
            .collect()
    }

    pub(crate) fn unresolved_body(&self) -> Option<(u64, &super::PieceRecord)> {
        self.unresolved()
            .filter(|(_, piece)| piece.unit_key.kind != UnitKind::ToolImage)
    }

    /// Recognize both the current hash mark and the older per-turn image key.
    pub(crate) fn image_attempted(&self, sha256: &str) -> bool {
        self.excluded
            .keys()
            .chain(self.latest.keys().map(|(key, _)| UnitKeyRef::from(key)))
            .any(|key| {
                if key.kind != UnitKind::ToolImage {
                    return false;
                }
                let key = key.native_key;
                key.strip_prefix("image:") == Some(sha256)
                    || key
                        .strip_prefix("img:")
                        .and_then(|key| key.rsplit_once(':'))
                        .is_some_and(|(_, hash)| hash == sha256)
            })
    }
}

/// Image attempts that count; a proven-unsent attempt (`NotSent`) does not.
pub(crate) const IMAGE_ATTEMPTS: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImageEntry {
    /// A native turn's first image occurrence, recorded before any of its obligations.
    ImageTurnOpened {
        source: SourceId,
        opener_offset: u64,
        /// The native turn id (`NativeTurn` in the writer).
        turn: String,
    },
    /// The turn ended (native idle or verified physical end); records at `end_offset` and later
    /// belong to a later turn.
    ImageTurnClosed {
        source: SourceId,
        turn: String,
        end_offset: u64,
    },
    /// One image owed to Discord; the first record for a key stands.
    ImageObligation(Box<ImageObligation>),
    /// A call still waiting for its result when its turn ended: a late result keeps this turn.
    ImageCall {
        source: SourceId,
        call_id: String,
        turn: String,
    },
    /// The image ends without an attachment; its result's omission notice is owed instead.
    ImageOmitted {
        unit_key: UnitKey,
        /// The writer's `OmitReason` name, e.g. `not_confirmed`.
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageObligation {
    /// `kind: ToolImage`, `native_key: img:{turn}:{sha256}` or `ref:{turn}:{call}:{index}`.
    pub unit_key: UnitKey,
    pub turn: String,
    /// Claude `tool_use_id` or Codex `call_id`; with `turn` it names the omission-notice group.
    pub call_id: String,
    pub image_index: u32,
    /// The raw record holding the bytes; an open obligation keeps its segment from GC.
    pub source: SourceId,
    pub record_start: u64,
    pub record_end: u64,
    /// Decoded-content SHA-256; `None` only for an external reference.
    pub sha256: Option<String>,
    pub media_type: Option<String>,
    pub size: Option<u64>,
    /// Shown in the caption; never part of the identity.
    pub display_name: String,
    /// Settlement marker in the caption, unique per turn and content.
    pub marker: String,
}

/// One turn's span in a source: `opener_offset <= offset < end_offset`, open-ended until Closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSpan {
    pub turn: String,
    pub opener_offset: u64,
    pub end_offset: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageState {
    /// Per source, ordered by opener offset and never overlapping.
    spans: HashMap<SourceId, Vec<TurnSpan>>,
    obligations: BTreeMap<UnitKey, ImageObligation>,
    omitted: BTreeMap<UnitKey, String>,
    /// `(source, call id)` to the call's turn; one turn per call.
    calls: HashMap<(SourceId, String), String>,
}

/// Replays one entry; an inconsistent entry is an ownership violation like any other.
pub(super) fn apply(ledger: &mut LedgerState, entry: ImageEntry) {
    let conflict = match &entry {
        ImageEntry::ImageOmitted { unit_key, .. } => omission_conflict(ledger, unit_key),
        _ => None,
    };
    if let Some(detail) = conflict.or_else(|| ledger.tool_images.apply(entry).err()) {
        ledger.violate(detail);
    }
}

/// An omission may end an image only before any attempt, after a proven-unsent attempt, after
/// the counted NotFound attempts, or after Discord refused the upload itself (400, 413).
fn omission_conflict(ledger: &LedgerState, key: &UnitKey) -> Option<String> {
    let attempts = attempts(ledger, key);
    let allowed = match attempts.last() {
        None | Some((_, Some(PieceOutcome::NotSent))) => true,
        Some((_, Some(PieceOutcome::NotFound))) => counted(&attempts) >= IMAGE_ATTEMPTS,
        Some((_, Some(PieceOutcome::Rejected(400 | 413)))) => true,
        Some(_) => false,
    };
    (!allowed).then(|| format!("image {} omitted against its attempts", key.native_key))
}

/// The omission notice's unit for one tool result: `omit:{turn}:{call}`.
pub(crate) fn notice_native_key(turn: &str, call_id: &str) -> String {
    format!("omit:{turn}:{call_id}")
}

impl ImageState {
    fn apply(&mut self, entry: ImageEntry) -> Result<(), String> {
        match entry {
            ImageEntry::ImageTurnOpened {
                source,
                opener_offset,
                turn,
            } => open_span(self.spans.entry(source).or_default(), turn, opener_offset),
            ImageEntry::ImageTurnClosed {
                source,
                turn,
                end_offset,
            } => {
                let spans = self.spans.get_mut(&source).map(Vec::as_mut_slice);
                close_span(spans.unwrap_or_default(), &turn, end_offset)
            }
            ImageEntry::ImageObligation(obligation) => {
                if obligation.unit_key.kind != UnitKind::ToolImage {
                    return Err(format!(
                        "image obligation {} is not a tool image",
                        obligation.unit_key.native_key
                    ));
                }
                // Same bytes under another file name: the first metadata stands.
                self.obligations
                    .entry(obligation.unit_key.clone())
                    .or_insert(*obligation);
                Ok(())
            }
            ImageEntry::ImageCall {
                source,
                call_id,
                turn,
            } => match self.calls.get(&(source.clone(), call_id.clone())) {
                Some(old) if *old != turn => Err(format!("call {call_id} moved to turn {turn}")),
                Some(_) => Ok(()),
                None => {
                    self.calls.insert((source, call_id), turn);
                    Ok(())
                }
            },
            ImageEntry::ImageOmitted { unit_key, reason } => {
                if !self.obligations.contains_key(&unit_key) {
                    return Err(format!("image {} omitted unowed", unit_key.native_key));
                }
                match self.omitted.get(&unit_key) {
                    Some(old) if *old != reason => Err(format!(
                        "image {} omitted again as {}",
                        unit_key.native_key, reason
                    )),
                    Some(_) => Ok(()),
                    None => {
                        self.omitted.insert(unit_key, reason);
                        Ok(())
                    }
                }
            }
        }
    }

    pub(crate) fn obligation(&self, key: &UnitKey) -> Option<&ImageObligation> {
        self.obligations.get(key)
    }

    pub(crate) fn omitted(&self, key: &UnitKey) -> Option<&str> {
        self.omitted.get(key).map(String::as_str)
    }

    /// Image and notice units this ledger owes, so a piece of `key` is never settled by the
    /// ordinary disposition alone.
    pub(crate) fn owns(&self, key: &UnitKey) -> bool {
        self.obligations.contains_key(key) || self.notice_keys().any(|notice| notice == *key)
    }

    pub(super) fn delivery_keys(&self) -> impl Iterator<Item = UnitKey> + '_ {
        self.obligations
            .keys()
            .filter(|key| !self.omitted.contains_key(*key))
            .cloned()
            .chain(self.notice_keys())
    }

    fn notice_keys(&self) -> impl Iterator<Item = UnitKey> + '_ {
        self.obligations
            .iter()
            .filter(|(key, _)| self.omitted.contains_key(*key))
            .map(|(_, obligation)| notice_key(obligation))
    }
}

fn open_span(spans: &mut Vec<TurnSpan>, turn: String, opener_offset: u64) -> Result<(), String> {
    if let Some(span) = spans.iter().find(|span| span.turn == turn) {
        if span.opener_offset == opener_offset {
            return Ok(());
        }
        return Err(format!("image turn {} reopened at {opener_offset}", turn));
    }
    // A new span starts after every recorded one and outside any of them.
    let blocked = spans.iter().any(|span| {
        span.opener_offset >= opener_offset || span.end_offset.is_none_or(|end| opener_offset < end)
    });
    if blocked {
        return Err(format!(
            "image turn {} opens at {opener_offset} inside or before another turn",
            turn
        ));
    }
    spans.push(TurnSpan {
        turn,
        opener_offset,
        end_offset: None,
    });
    Ok(())
}

fn close_span(spans: &mut [TurnSpan], turn: &str, end_offset: u64) -> Result<(), String> {
    let Some(position) = spans.iter().position(|span| span.turn == turn) else {
        return Err(format!("image turn {} closed unopened", turn));
    };
    let (opener, end) = (spans[position].opener_offset, spans[position].end_offset);
    // No later turn may start inside the closed range.
    let overlaps = spans
        .iter()
        .any(|span| span.opener_offset > opener && span.opener_offset < end_offset);
    match end {
        // A replayed or repeated close of the same boundary is the same fact.
        Some(end) if end == end_offset => Ok(()),
        Some(end) => Err(format!(
            "image turn {} closed at {end_offset} after {end}",
            turn
        )),
        None if end_offset <= opener || overlaps => {
            Err(format!("image turn {} cannot close at {end_offset}", turn))
        }
        None => {
            spans[position].end_offset = Some(end_offset);
            Ok(())
        }
    }
}

fn notice_key(obligation: &ImageObligation) -> UnitKey {
    UnitKey {
        native_key: notice_native_key(&obligation.turn, &obligation.call_id),
        ..obligation.unit_key.clone()
    }
}

/// `(serial, outcome)` of every attempt of `key`, oldest first.
fn attempts<'a>(ledger: &'a LedgerState, key: &UnitKey) -> Vec<(u64, Option<&'a PieceOutcome>)> {
    let pieces = ledger
        .pieces
        .iter()
        .filter(|(_, piece)| piece.unit_key == *key);
    pieces
        .map(|(&serial, piece)| (serial, piece.outcome.as_ref()))
        .collect()
}

fn counted(attempts: &[(u64, Option<&PieceOutcome>)]) -> usize {
    let unsent = |outcome: &Option<&PieceOutcome>| matches!(outcome, Some(PieceOutcome::NotSent));
    attempts
        .iter()
        .filter(|(_, outcome)| !unsent(outcome))
        .count()
}
