use super::*;
use crate::services::tui_o::store::rotation::SettledParkedPrefix;
use std::collections::btree_map::Entry;
use std::ops::Range;

use crate::services::tui_o::store::ledger::{
    LedgerState,
    settlement::{MAX_HOLES, ReplayScope},
};
use crate::services::tui_o::writer::{
    ReplaySummary,
    boot::Backfill,
    input_notices::needs_origin,
    replay::{acked, independent_hole},
};

fn independent_tail(
    (channel_id, provider): (u64, ShadowProvider),
) -> impl FnMut(&SpoolFrame, u32, &LedgerState) -> bool {
    move |frame, version, ledger| {
        use crate::services::tui_o::shadow::{UnitKey, identity::classify_with_version};
        let SpoolFrame::Record(record) = frame else {
            return true;
        };
        let Ok(value) = serde_json::from_slice(&record.line) else {
            return false;
        };
        classify_with_version(provider, &value, version)
            .into_iter()
            .all(|fact| {
                let (RecordFact::Unit(native_key, kind, _)
                | RecordFact::Announced(native_key, kind)) = fact
                else {
                    return true;
                };
                let key = UnitKey {
                    channel_id,
                    provider,
                    native_key,
                    kind,
                };
                ledger.excluded(&key).is_none() && ledger.latest_piece(&key, 0).is_none()
            })
    }
}

struct ReplayOwe<'a, O> {
    owed: &'a mut O,
    ledger: &'a LedgerState,
    original: Range<u64>,
    holes: &'a mut Option<Vec<Range<u64>>>,
}

impl<O: Owe> Owe for ReplayOwe<'_, O> {
    fn owe(
        &mut self,
        source: &SourceId,
        record: &crate::services::tui_o::shadow::CapturedRecord,
        derived: Vec<Derived>,
    ) {
        if let Some(holes) = self.holes.as_mut() {
            let mut pending = derived.iter().filter(|item| !acked(self.ledger, item));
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

impl<B: BindingEvents> Sources<B> {
    pub(super) fn replay_cursor(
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
            .replay_scope(source.0, deriver.replay_projection())
            .filter(|_| !deriver.requires_source_history(source.0));
        let mut holes = scope
            .filter(|_| {
                store.cursor(source.0).is_some_and(|cursor| cursor.retired)
                    || self.current.historical(source.0)
            })
            .map(|_| Vec::new());
        let mut captured_any = false;
        let records = &mut replay.records;
        let derive = &mut replay.costs.derive;
        replay.costs.spool_calls += 1;
        let (channel, provider) = (self.channel, self.provider);
        let mut visit = |frame, identity_version, ledger: &LedgerState| {
            let SpoolFrame::Record(record) = frame else {
                return;
            };
            let original = record.start..record.end;
            *records += 1;
            captured_any = true;
            add_elapsed(derive, || {
                if let Some(kept) = holes.as_mut()
                    && deriver.input_notices_enabled()
                    && needs_origin(&record)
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
                independent_tail((channel, provider)),
                &mut visit,
            ),
            None => store
                .for_each_frame_with_ledger(source.0, &mut visit)
                .map(|()| false),
        })
        .map_err(halted("spool replay"))?;
        let finished = self.finish_source(store, deriver, owed, source.0, bindings)?;
        if let (Some(scope), Some(holes), Some(through)) = (scope, holes, finished)
            && !skipped
            && captured_any
            && store
                .cursor(source.0)
                .is_some_and(|cursor| cursor.captured_through == through)
            && deriver.ready_to_certify(source.0)
        {
            replay.backfill.push(Backfill {
                source: source.0.clone(),
                scope,
                holes,
                captured_any,
            });
        }
        Ok(captured_any || skipped)
    }

    pub(in crate::services::tui_o::writer) fn replay_scope(
        &self,
        source: &SourceId,
        projection: u8,
    ) -> Option<ReplayScope> {
        if self.refined.contains(source)
            || self.suspension.contains(source)
            || self.rotation.links.values().any(|link| {
                link.parent.as_ref() == Some(source)
                    || link
                        .hot_candidate
                        .as_ref()
                        .is_some_and(|hot| &hot.parent == source)
            })
        {
            return None;
        }
        match self.rotation.links.get(&source_key(source)) {
            None => Some((0, 0, projection)),
            Some(link) if link.parent.is_none() && link.hot_candidate.is_none() => {
                match link.boundary {
                    Boundary::Owed { from } => Some((link.seq, from, projection)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn backfill_replayed(
        &self,
        store: &mut ChannelStore,
        deriver: &UnitDeriver,
        candidates: Vec<Backfill>,
    ) -> Result<(), WriterAlarm> {
        for candidate in candidates {
            let source = &candidate.source;
            if self.replay_scope(source, deriver.replay_projection()) == Some(candidate.scope)
                && deriver.ready_to_certify(source)
                && store.cursor(source).is_some_and(|cursor| {
                    cursor.retired
                        || (self.current.historical(source)
                            && deriver
                                .replay_closed_at(&source_key(source), cursor.captured_through))
                })
            {
                store
                    .backfill_replay(
                        source,
                        candidate.scope,
                        &candidate.holes,
                        candidate.captured_any,
                    )
                    .map_err(halted("settled replay backfill"))?;
            }
        }
        Ok(())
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
