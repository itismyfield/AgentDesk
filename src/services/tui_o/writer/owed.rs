//! Verified owed work: each item keeps the stored source and native range it came from, gains an
//! origin only from a fresh validated sidecar read, and posts only under its exact permit.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use super::deliver::{ChannelWriter, Step};
use super::pieces::{Derived, OwedWork, TOOL_CALL_CARD};
use super::rotation::Owe;
use super::rotation::provenance::origin;
use super::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use crate::services::tui_o::shadow::identity::{RecordFact, classify};
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, SourceId, UnitKey, UnitKind};
use crate::services::tui_o::store::codex_provenance::Sidecar;
use crate::services::tui_o::store::ledger::tool_cards::{Row, card_key as closing_key};
use crate::services::tui_o::store::ledger::{
    LedgerState, PieceOutcome, SettledCoord, settlement::ReplayScope,
};
use crate::services::tui_o::store::spool::source_key;
use crate::services::tui_o::store::{ChannelStore, StoreError};
use crate::services::tui_prompt_dedupe::codex_verified::provenance::admission;

type Coordinate = (SourceId, Range<u64>);

/// Capacity an emptied work queue keeps for reuse; a larger restart backlog is given back.
const KEEP_WORK_CAPACITY: usize = 64;

/// Drops the allocation of a drained queue that grew past the reusable size.
fn release_drained(work: &mut Vec<OwedWork>) {
    if work.is_empty() && work.capacity() > KEEP_WORK_CAPACITY {
        *work = Vec::new();
    }
}

pub(crate) struct OwedLog {
    #[cfg(test)]
    replay_metadata: Option<ReplayMetadata>,
    replay_deferred: bool,
    channel: u64,
    provider: ShadowProvider,
    pub work: Vec<OwedWork>,
    /// Every source and range a unit key was owed from, a repeat that derived nothing included.
    pub associations: BTreeMap<UnitKey, Vec<Coordinate>>,
    pending_card_members: Vec<UnitKey>,
    card_members: BTreeMap<UnitKey, Vec<UnitKey>>,
}

impl OwedLog {
    pub(crate) fn new(channel: u64, provider: ShadowProvider) -> Self {
        let (work, associations) = (Vec::new(), BTreeMap::new());
        Self {
            #[cfg(test)]
            replay_metadata: None,
            replay_deferred: false,
            channel,
            provider,
            work,
            associations,
            pending_card_members: Vec::new(),
            card_members: BTreeMap::new(),
        }
    }

    fn card_coordinates(&self, key: &UnitKey) -> Vec<Coordinate> {
        let Some(members) = self.card_members.get(key) else {
            return Vec::new();
        };
        let coordinates: Option<Vec<_>> = members
            .iter()
            .map(|member| {
                let candidates = self.associations.get(member)?;
                let first = candidates.first()?;
                candidates
                    .iter()
                    .all(|candidate| candidate == first)
                    .then(|| first.clone())
            })
            .collect();
        coordinates.unwrap_or_default()
    }

    fn register_card(&mut self, key: &UnitKey) {
        let mut members = std::mem::take(&mut self.pending_card_members);
        if !members
            .last()
            .is_some_and(|member| closing_key(member) == *key)
        {
            members.clear();
        }
        self.card_members.insert(key.clone(), members);
    }

    pub(super) fn record_card_members(&mut self, rows: &[Row]) {
        if let Some(last) = rows.last() {
            let members: Vec<_> = rows.iter().map(|row| row.key.clone()).collect();
            self.pending_card_members
                .retain(|member| !members.contains(member));
            self.card_members.insert(closing_key(&last.key), members);
        }
    }

    pub(super) fn owe_timed_card(
        &mut self,
        derived: Derived,
        rows: &[Row],
    ) -> Result<(), &'static str> {
        let (source, range) = rows
            .last()
            .and_then(|last| self.associations.get(&last.key)?.last().cloned())
            .ok_or("timed tool card has no native coordinate")?;
        self.work.push(OwedWork {
            derived,
            source,
            range,
            origin: None,
        });
        Ok(())
    }
}

impl Owe for OwedLog {
    fn finish_replay(&mut self, ledger: &LedgerState) -> super::ReplaySummary {
        #[cfg(test)]
        {
            self.replay_metadata = Some(ReplayMetadata {
                associations: self.associations.clone(),
                cards: self.card_members.clone(),
                pending: self.pending_card_members.clone(),
            });
        }
        let summary =
            super::replay::filter(ledger, |keep| self.work.retain(|work| keep(&work.derived)));
        release_drained(&mut self.work);
        self.replay_deferred = summary.deferred;
        summary
    }

    fn owe(&mut self, source: &SourceId, record: &CapturedRecord, derived: Vec<Derived>) {
        let range = record.start..record.end;
        let value = serde_json::from_slice(&record.line).unwrap_or_default();
        for fact in classify(self.provider, &value) {
            if let RecordFact::Unit(native_key, kind, _) = fact {
                let (channel_id, provider) = (self.channel, self.provider);
                let key = UnitKey {
                    channel_id,
                    provider,
                    native_key,
                    kind,
                };
                let association = (source.clone(), range.clone());
                self.associations.entry(key).or_default().push(association);
            }
        }
        for derived in derived {
            if let Derived::Excluded { unit_key, reason } = &derived
                && unit_key.kind == UnitKind::Tool
                && reason == TOOL_CALL_CARD
            {
                self.pending_card_members.push(unit_key.clone());
            }
            if let Some(key) = card_key(&derived) {
                self.register_card(key);
            }
            // A closing prompt or another source cannot lend its origin to earlier tools.
            let (source, range) = card_key(&derived)
                .and_then(|key| self.card_coordinates(key).last().cloned())
                .unwrap_or_else(|| (source.clone(), range.clone()));
            self.work.push(OwedWork {
                derived,
                source,
                range,
                origin: None,
            });
        }
    }
}

#[cfg(test)]
struct ReplayMetadata {
    associations: BTreeMap<UnitKey, Vec<Coordinate>>,
    cards: BTreeMap<UnitKey, Vec<UnitKey>>,
    pending: Vec<UnitKey>,
}

impl OwedLog {
    pub(super) fn refilter_after_open(
        &mut self,
        ledger: &LedgerState,
    ) -> Option<super::ReplaySummary> {
        super::replay::after_open(&mut self.replay_deferred, ledger)
            .then(|| self.finish_replay(ledger))
    }
}

fn card_key(derived: &Derived) -> Option<&UnitKey> {
    match derived {
        Derived::Piece(piece)
            if piece.unit_key.kind == UnitKind::Tool
                && piece.unit_key.native_key.ends_with("#card") =>
        {
            Some(&piece.unit_key)
        }
        _ => None,
    }
}

/// What one re-evaluation read: no origin is kept unless the whole read succeeded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reevaluation {
    Missing,
    Unavailable(&'static str),
    Present { attributed: usize },
}

#[cfg(test)]
thread_local! {
    /// Spooled records matched against owed work, one per record read.
    pub(crate) static PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reevaluate(
    store: &mut ChannelStore,
    work: &mut [OwedWork],
) -> Result<Reevaluation, StoreError> {
    let coordinates = work
        .iter()
        .map(|item| vec![(item.source.clone(), item.range.clone())])
        .collect::<Vec<_>>();
    reevaluate_at(store, work, &coordinates)
}

/// Every required native record must share one closed span; an empty set remains Unknown.
fn reevaluate_at(
    store: &mut ChannelStore,
    work: &mut [OwedWork],
    coordinates: &[Vec<Coordinate>],
) -> Result<Reevaluation, StoreError> {
    let snapshot = match store.codex_provenance() {
        Sidecar::Present(snapshot) => snapshot,
        Sidecar::Missing => return Ok(demote(work, Reevaluation::Missing)),
        Sidecar::Unavailable(reason) => return Ok(demote(work, Reevaluation::Unavailable(reason))),
    };
    let mut seen = HashMap::new();
    let mut found = Vec::with_capacity(coordinates.len());
    for members in coordinates {
        let mut current = Vec::with_capacity(members.len());
        for (source, range) in members {
            let key = (source, range.start, range.end);
            let value = match seen.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let record = match store.seek_record(source, range) {
                        Ok(record) => record,
                        Err(error) => {
                            demote(work, Reevaluation::Missing);
                            return Err(error);
                        }
                    };
                    entry.insert(record.and_then(|record| {
                        #[cfg(test)]
                        PROBES.with(|probes| probes.set(probes.get() + 1));
                        origin(&snapshot, source, &record)
                    }))
                }
            };
            current.push(value.clone());
        }
        found.push(current);
    }
    let mut attributed = 0;
    for (item, origins) in work.iter_mut().zip(found) {
        item.origin = origins.last().cloned().flatten().filter(|last| {
            origins.iter().all(|origin| {
                origin
                    .as_ref()
                    .is_some_and(|origin| origin.span == last.span)
            })
        });
        attributed += usize::from(item.origin.is_some());
    }
    Ok(Reevaluation::Present { attributed })
}

fn demote(work: &mut [OwedWork], outcome: Reevaluation) -> Reevaluation {
    work.iter_mut().for_each(|item| item.origin = None);
    outcome
}

fn unit_key(derived: &Derived) -> Option<&UnitKey> {
    match derived {
        Derived::Piece(piece) | Derived::Image(piece, _) => Some(&piece.unit_key),
        Derived::Excluded { unit_key, .. } => Some(unit_key),
        Derived::Blocked { .. } => None,
    }
}

pub(super) fn acked(ledger: &LedgerState, derived: &Derived) -> bool {
    match derived {
        Derived::Piece(piece)
            if piece.unit_key.kind == UnitKind::InputNotice && piece.index == 0 =>
        {
            ledger.input_notice_settled(&piece.unit_key)
        }
        Derived::Piece(piece) | Derived::Image(piece, _) => {
            let latest = ledger.latest_piece(&piece.unit_key, piece.index);
            let posted =
                latest.is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_))));
            posted || ledger.excluded(&piece.unit_key).is_some()
        }
        Derived::Excluded { unit_key, .. } => ledger.excluded(unit_key).is_some(),
        Derived::Blocked { .. } => false,
    }
}

/// One FIFO pass. A piece posts only under its exact episode permit; work of an episode it
/// cannot identify stops the pass, and work behind held work of its episode or unit key waits.
/// `delivered` runs after each settled work leaves the log.
pub(crate) async fn deliver_owed<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
    writer: &mut ChannelWriter<P, L, A>,
    log: &mut OwedLog,
    mut scope: impl FnMut(&SourceId) -> Option<ReplayScope>,
    mut delivered: impl FnMut(&mut ChannelWriter<P, L, A>, &OwedLog),
) {
    let coordinates = log
        .work
        .iter()
        .map(|work| {
            card_key(&work.derived)
                .map(|key| log.card_coordinates(key))
                .unwrap_or_else(|| vec![(work.source.clone(), work.range.clone())])
        })
        .collect::<Vec<_>>();
    for (work, members) in log.work.iter_mut().zip(&coordinates) {
        if card_key(&work.derived).is_some()
            && let Some((source, range)) = members.last()
        {
            work.source = source.clone();
            work.range = range.clone();
        }
    }
    if reevaluate_at(writer.store(), &mut log.work, &coordinates).is_err() {
        return;
    }
    let (mut held_units, mut held_episodes) = (HashSet::new(), HashSet::new());
    let mut at = 0;
    let mut budget = super::replay::Budget::new();
    while at < log.work.len() {
        if writer.stopping() {
            return;
        }
        let work = &log.work[at];
        let unit = unit_key(&work.derived).cloned();
        let episode = (work.origin.as_ref()).map(|o| {
            (
                o.span.episode.user_message_id,
                o.span.episode.turn_nonce.clone(),
            )
        });
        let behind = unit.as_ref().is_some_and(|unit| held_units.contains(unit))
            || episode.as_ref().is_some_and(|e| held_episodes.contains(e));
        let already_uploaded = matches!(&work.derived,
            Derived::Image(_, attachment) if attachment.already_uploaded);
        let record = match (&work.derived, &work.origin) {
            _ if behind => Err("held_behind_earlier_work"),
            _ if already_uploaded => Ok(None),
            (Derived::Piece(_) | Derived::Image(..), None) => return,
            (Derived::Piece(_) | Derived::Image(..), Some(origin)) => {
                admission::lookup(origin).map(Some)
            }
            _ => Ok(None),
        };
        let step = match &record {
            Ok(record) => {
                let admitted = record.as_deref().zip(work.origin.as_ref());
                let mut coord = SettledCoord::new(work.source.clone(), work.range.clone());
                if log.work.len()
                    <= crate::services::tui_o::store::ledger::settlement::MAX_HOLES + 1
                    && writer
                        .store()
                        .cursor(&coord.source)
                        .is_some_and(|cursor| cursor.retired)
                    && let Some(scope) = scope(&coord.source)
                {
                    let holes: Option<Vec<_>> = log
                        .work
                        .iter()
                        .enumerate()
                        .filter(|(index, pending)| {
                            *index != at
                                && (pending.source == coord.source
                                    || card_key(&pending.derived).is_some())
                        })
                        .map(|(_, pending)| {
                            super::replay::independent_hole(&pending.derived)
                                .then(|| pending.range.clone())
                        })
                        .collect();
                    if let Some(holes) = holes
                        && let Err(error) =
                            writer.store().certify_settlement(&mut coord, scope, &holes)
                    {
                        writer.stop(WriterAlarm::Halted {
                            detail: format!("settled replay: {error:?}"),
                        });
                        return;
                    }
                }
                writer
                    .deliver_admitted(&work.derived, admitted, Some(coord))
                    .await
            }
            Err(_) => Step::Withheld,
        };
        if step == Step::Done {
            writer.boot.drained();
        }
        if let Some(summary) = log.refilter_after_open(writer.store().ledger()) {
            writer.boot.replay("refilter", 0, summary, 0);
            delivered(writer, log);
            at = 0;
            budget.yield_if_due().await;
            continue;
        }
        match step {
            Step::Done
                if already_uploaded || acked(writer.store().ledger(), &log.work[at].derived) =>
            {
                if let Some(key) = card_key(&log.work[at].derived) {
                    log.card_members.remove(key);
                }
                log.work.remove(at);
                release_drained(&mut log.work);
                delivered(writer, log);
                budget.yield_if_due().await;
                continue;
            }
            Step::Done | Step::Withheld => {}
            Step::LeaseBusy | Step::NoGateway | Step::Stopped => return,
        }
        held_units.extend(unit);
        held_episodes.extend(episode);
        at += 1;
        budget.yield_if_due().await;
    }
}

/// Spool keys still owed: each work's own source and every source its unit key was read from.
pub(crate) fn protected(log: &OwedLog) -> HashSet<String> {
    let mut keys: HashSet<String> = log.work.iter().map(|w| source_key(&w.source)).collect();
    for unit in log.work.iter().filter_map(|work| unit_key(&work.derived)) {
        let sources = log.associations.get(unit).into_iter().flatten();
        keys.extend(sources.map(|(source, _)| source_key(source)));
    }
    keys
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod test_support;

#[cfg(all(test, unix))]
#[path = "owed_tests.rs"]
pub(crate) mod tests;
