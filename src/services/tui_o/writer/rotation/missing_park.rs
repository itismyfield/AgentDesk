use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, UnitKey, identity::classify_with_version};
use crate::services::tui_o::store::rotation::SettledParkedPrefix;
use std::collections::btree_map::Entry;
use std::ops::Range;

use crate::services::tui_o::store::ledger::{
    LedgerState, PieceOutcome,
    exclusion_reason::INPUT_NOTICE_MIGRATION_FLOOR,
    settlement::{MAX_HOLES, ReplayScope},
};
use crate::services::tui_o::writer::{
    ReplaySummary, boot::Backfill, input_notices::native_input, owed::acked,
    replay::independent_hole,
};

struct ReplayOwe<'a, O> {
    owed: &'a mut O,
    ledger: &'a LedgerState,
    original: Range<u64>,
    holes: &'a mut Option<Vec<Range<u64>>>,
    settled: &'a mut bool,
}

impl<O: Owe> Owe for ReplayOwe<'_, O> {
    fn owe(&mut self, source: &SourceId, record: &CapturedRecord, derived: Vec<Derived>) {
        if let Some(holes) = self.holes.as_mut() {
            let ledger = self.ledger;
            let settled = &mut *self.settled;
            let mut pending = derived.iter().filter(|item| {
                let done = acked(ledger, item);
                *settled |= done;
                !done
            });
            if let Some(first) = pending.next() {
                if !independent_hole(first)
                    || pending.any(|item| !independent_hole(item))
                    || self.original != (record.start..record.end)
                    || holes.len() >= MAX_HOLES
                {
                    *self.holes = None;
                } else if holes.last() != Some(&self.original) {
                    holes.push(self.original.clone());
                }
            }
        }
        self.owed.owe(source, record, derived);
    }

    fn finish_replay(&mut self, ledger: &LedgerState) -> ReplaySummary {
        self.owed.finish_replay(ledger)
    }
}

fn posted_or_excluded(ledger: &LedgerState, key: &UnitKey) -> bool {
    ledger.excluded(key).is_some()
        || ledger
            .latest_piece(key, 0)
            .is_some_and(|(_, piece)| matches!(piece.outcome, Some(PieceOutcome::Posted(_))))
}

fn settled_notice(
    channel: u64,
    source: &SourceId,
    record: &CapturedRecord,
    version: u32,
    ledger: &LedgerState,
) -> bool {
    let Ok(row) = serde_json::from_slice(&record.line) else {
        return false;
    };
    let Some(native_key) = native_input(&row).and_then(|input| input.uuid) else {
        return false;
    };
    let provider = ShadowProvider::Claude;
    if !classify_with_version(provider, &row, version)
        .iter()
        .all(|fact| matches!(fact, RecordFact::Prompt(..)))
    {
        return false;
    }
    let key = UnitKey {
        channel_id: channel,
        provider,
        native_key,
        kind: UnitKind::InputNotice,
    };
    let notices = ledger.input_notices();
    let id = (source.clone(), record.start, record.end);
    if notices.unresolved.contains_key(&id) {
        return false;
    }
    match notices.evidence.get(&id) {
        Some(evidence) => {
            evidence.unit_key.as_ref() == Some(&key)
                && evidence.same_record(&record.line)
                && posted_or_excluded(ledger, &key)
        }
        None => {
            ledger.excluded(&key) == Some(INPUT_NOTICE_MIGRATION_FLOOR)
                && notices.migration.as_ref().is_some_and(|snapshot| {
                    snapshot
                        .sources
                        .iter()
                        .any(|entry| entry.source == *source && record.end <= entry.lower)
                })
        }
    }
}

impl<B: BindingEvents> Sources<B> {
    pub(in crate::services::tui_o::writer::rotation) fn replay_cursor(
        &mut self,
        store: &mut ChannelStore,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: (&SourceId, &str),
        replay: &mut ResumeReplay,
        bindings: Option<&[BindingEvent]>,
    ) -> Result<bool, WriterAlarm> {
        if self.defer_replay(store, deriver, source.0) {
            return Ok(false);
        }
        let scope = self
            .replay_scope(source.0, deriver.replay_projection(), Some(store))
            .filter(|_| !deriver.requires_source_history(source.0));
        if let Some(scope) = scope
            && let Some(captured) = store.settled_retired_capture(source.0, scope)
        {
            self.finish_source(store, deriver, owed, source.0, bindings)?;
            return Ok(captured);
        }
        if self.provider == ShadowProvider::Claude
            && deriver.input_notices_enabled()
            && let Some(scope) = scope
            && store
                .retired_holes_settled(source.0, scope, |record, version, ledger| {
                    settled_notice(self.channel, source.0, record, version, ledger)
                })
                .map_err(halted("retired notice replay"))?
        {
            self.finish_source(store, deriver, owed, source.0, bindings)?;
            return Ok(true);
        }
        replay.costs.sources += 1;
        let mut holes = scope.map(|_| Vec::new());
        let (mut captured_any, mut settled) = (false, false);
        let records = &mut replay.records;
        let derive = &mut replay.costs.derive;
        replay.costs.spool_calls += 1;
        let route = (self.channel, self.provider);
        let mut visit = |frame, identity_version, ledger: &LedgerState| {
            let SpoolFrame::Record(record) = frame else {
                return;
            };
            let original = record.start..record.end;
            *records += 1;
            captured_any = true;
            add_elapsed(derive, || {
                if let Some(kept) = holes.as_mut()
                    && deriver.notice_can_owe(&record)
                    && !ledger.input_notices().settled.contains_key(&(
                        source.0.clone(),
                        record.start,
                        record.end,
                    ))
                {
                    if kept.len() < MAX_HOLES {
                        kept.push(original.clone());
                    } else {
                        holes = None;
                    }
                }
                let prior_holes = holes.as_ref().map(Vec::len);
                let mut output = ReplayOwe {
                    owed: &mut *owed,
                    ledger,
                    original,
                    holes: &mut holes,
                    settled: &mut settled,
                };
                self.owe_frame(
                    deriver,
                    &mut output,
                    source,
                    &record,
                    (identity_version, bindings),
                );
                if (prior_holes != holes.as_ref().map(Vec::len)
                    || holes
                        .as_ref()
                        .and_then(|kept| kept.last())
                        .is_some_and(|range| range.start == record.start))
                    && deriver.upload_input_source().is_some()
                {
                    holes = None;
                }
            });
        };
        let skipped = add_elapsed(&mut replay.costs.spool, || match scope {
            Some(scope) => store.for_each_replay_frame(
                source.0,
                scope,
                |frame, version, ledger| match frame {
                    SpoolFrame::Record(record) => {
                        UnitDeriver::independent_replay_tail(route, record, version, ledger)
                    }
                    SpoolFrame::Skipped { .. } => true,
                },
                &mut visit,
            ),
            None => store
                .for_each_frame_with_ledger(source.0, &mut visit)
                .map(|()| false),
        })
        .map_err(halted("spool replay"))?;
        let finished = self.finish_source(store, deriver, owed, source.0, bindings)?;
        if let (Some(scope), Some(holes), Some(through)) = (scope, holes, finished)
            && let Some(cursor) = store.cursor(source.0)
            && cursor.captured_through == through
            && ((!skipped && captured_any) || (skipped && cursor.retired && holes.is_empty()))
            && deriver.ready_to_certify(source.0)
        {
            replay.backfill.push(Backfill {
                source: source.0.clone(),
                scope,
                holes,
                settled,
            });
        }
        Ok(captured_any || skipped)
    }

    pub(in crate::services::tui_o::writer::rotation) fn boundary_scope(
        &self,
        source: &SourceId,
        projection: u8,
    ) -> Option<ReplayScope> {
        if self.refined.contains(source) || self.suspension.contains(source) {
            return None;
        }
        let Some(link) = self.rotation.link(source) else {
            return Some((0, 0, projection));
        };
        let Boundary::Owed { from } = link.boundary else {
            return None;
        };
        if let Some(parent) = &link.parent {
            self.native.as_ref()?;
            claude_boundary::parent_from(&self.rotation, parent)?;
        } else if link.hot_candidate.is_some() {
            return None;
        }
        Some((link.seq, from, projection))
    }

    pub(in crate::services::tui_o::writer) fn replay_scope(
        &self,
        source: &SourceId,
        projection: u8,
        store: Option<&ChannelStore>,
    ) -> Option<ReplayScope> {
        let scope = self.boundary_scope(source, projection)?;
        if let Some(link) = self.rotation.link(source)
            && let Some(parent) = &link.parent
        {
            if store.is_some_and(|s| self.retired_fork_certified(s, link)) {
                return Some(scope);
            }
            self.lineage.get(&source_key(parent))?;
        }
        if self.rotation.links.values().any(|link| {
            (link.parent.as_ref() == Some(source)
                || link
                    .hot_candidate
                    .as_ref()
                    .is_some_and(|hot| &hot.parent == source))
                && !store.is_some_and(|s| self.retired_fork_certified(s, link))
        }) {
            return None;
        }
        Some(scope)
    }

    pub(in crate::services::tui_o::writer::rotation) fn backfill_replayed(
        &self,
        store: &mut ChannelStore,
        deriver: &UnitDeriver,
        candidates: Vec<Backfill>,
    ) -> Result<(), WriterAlarm> {
        for candidate in candidates {
            let source = &candidate.source;
            if self.replay_scope(source, deriver.replay_projection(), Some(store))
                == Some(candidate.scope)
                && deriver.ready_to_certify(source)
                && store.cursor(source).is_some_and(|cursor| {
                    cursor.retired
                        || if self.current.historical(source) {
                            deriver.replay_closed_at(&source_key(source), cursor.captured_through)
                        } else {
                            candidate.settled
                        }
                })
            {
                store
                    .backfill_replay(source, candidate.scope, &candidate.holes)
                    .map_err(halted("settled replay backfill"))?;
            }
        }
        Ok(())
    }

    pub(in crate::services::tui_o::writer) fn certify_ended(
        &self,
        store: &mut ChannelStore,
        source: &SourceId,
    ) -> Result<usize, WriterAlarm> {
        let ended = store.cursor(source).is_some_and(|cursor| cursor.retired);
        let retained = store.retained_segments(source);
        if !ended || retained == 0 {
            return Ok(0);
        }
        let ledger = store.ledger();
        let notices = ledger.input_notices();
        let unpublished = notices.evidence.iter().any(|(id, notice)| {
            id.0 == *source
                && (notices.unresolved.contains_key(id)
                    || (!notices.settled.contains_key(id)
                        && !notice
                            .unit_key
                            .as_ref()
                            .is_some_and(|key| posted_or_excluded(ledger, key))))
        });
        if unpublished {
            return Ok(retained);
        }
        if let Some(scope) = self.replay_scope(source, self.replay_projection, Some(store)) {
            store
                .backfill_replay(source, scope, &[])
                .map_err(halted("settled replay"))?;
        }
        let certified = self
            .rotation
            .link(source)
            .is_none_or(|link| link.parent.is_none() || self.retired_fork_certified(store, link));
        Ok(usize::from(!certified))
    }

    pub(super) fn park_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        unsealed: bool,
    ) -> bool {
        let reader = &self.readers[index];
        let Some(cursor) = writer.store().cursor(&reader.source) else {
            return false;
        };
        let superseded = self.current.historical(&reader.source);
        if cursor.retired
            || (!superseded && self.archived_source(&reader.source))
            || reader.drain_to.is_some()
            || !(superseded || self.producer_absent)
            || (!superseded && unsealed)
            || !matches!(
                Fingerprint::path(&reader.source),
                Err((SourceAnomalyKind::Missing, _))
            )
        {
            return false;
        }
        if let Entry::Vacant(entry) = self.rotation.missing_parked.entry(reader.key.clone()) {
            tracing::warn!(target: super::PARK_LOG_TARGET, channel = self.channel,
                path = %reader.source.path.display(), captured_through = cursor.captured_through,
                "[tui_o] missing source parked; later bytes cannot be recovered");
            entry.insert(None);
            self.dirty = true;
        }
        self.readers[index].parked = true;
        true
    }

    fn parked_replay_boundary(&self, cursor: &Cursor, key: &str) -> Option<(u64, u64)> {
        let historical = self.current.historical(&cursor.source);
        if cursor.retired
            || (!historical && (!self.producer_absent || self.archived_source(&cursor.source)))
            || self.rotation.successors.get(key).is_some_and(|next| {
                next.drain_to
                    .is_some_and(|end| end > cursor.captured_through)
            })
        {
            return None;
        }
        // A fork or provisional start can change which records it owes on a later resume.
        match self.rotation.links.get(key) {
            None => Some((0, 0)),
            Some(link) if link.parent.is_none() && link.hot_candidate.is_none() => {
                match link.boundary {
                    Boundary::Owed { from } => Some((link.seq, from)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn settled_parked_replay(&self, cursor: &Cursor, key: &str) -> Option<bool> {
        let mark = self.rotation.missing_parked.get(key)?.as_ref()?;
        let boundary = self.parked_replay_boundary(cursor, key)?;
        (mark.through == cursor.captured_through
            && mark.prefix_hash == cursor.prefix_hash
            && (mark.bind_seq, mark.owed_from) == boundary)
            .then_some(mark.captured_any)
    }

    pub(in crate::services::tui_o::writer) fn record_settled_parked<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &UnitDeriver,
    ) -> Result<(), WriterAlarm> {
        let mut changed = false;
        for reader in self.readers.iter().filter(|reader| {
            reader.parked
                && !self.refined.contains(&reader.source)
                && !deriver.has_pending_parked_projection(&reader.source.path)
        }) {
            let Some(cursor) = writer.store().cursor(&reader.source) else {
                continue;
            };
            let Some((bind_seq, owed_from)) = self.parked_replay_boundary(cursor, &reader.key)
            else {
                continue;
            };
            if self.settled_parked_replay(cursor, &reader.key).is_some() {
                continue;
            }
            let mark = SettledParkedPrefix {
                through: cursor.captured_through,
                prefix_hash: cursor.prefix_hash.clone(),
                bind_seq,
                owed_from,
                captured_any: reader.captured_any,
            };
            self.rotation
                .missing_parked
                .insert(reader.key.clone(), Some(mark));
            changed = true;
        }
        if changed {
            self.dirty = true;
            self.flush(writer)?;
        }
        Ok(())
    }
}
