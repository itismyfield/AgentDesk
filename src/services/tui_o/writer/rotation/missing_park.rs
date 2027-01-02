use super::*;
use crate::services::tui_o::shadow::SourceBinding;
use crate::services::tui_o::store::rotation::SettledParkedPrefix;
use crate::services::tui_o::store::spool::{
    BackfillDecision, ReplayContext, ReplayDecision, ReplayPass,
};
use std::collections::btree_map::Entry;
use std::ops::Range;

use crate::services::tui_o::store::ledger::{
    LedgerState,
    settlement::{MAX_HOLES, ReplayScope},
};
use crate::services::tui_o::writer::{
    ReplaySummary, boot::Backfill, owed::acked, replay::independent_hole,
    restart_end::scope_matches,
};

struct ReplayOwe<'a, O> {
    owed: &'a mut O,
    ledger: &'a LedgerState,
    original: Option<Range<u64>>,
    holes: &'a mut Option<Vec<Range<u64>>>,
    settled: &'a mut bool,
}

impl<O: Owe> Owe for ReplayOwe<'_, O> {
    fn owe(
        &mut self,
        source: &SourceId,
        record: &crate::services::tui_o::shadow::CapturedRecord,
        derived: Vec<Derived>,
    ) {
        if let Some(holes) = self.holes.as_mut() {
            let ledger = self.ledger;
            let settled = &mut *self.settled;
            let mut pending = derived.iter().filter(|item| {
                let done = acked(ledger, item);
                *settled |= done;
                !done
            });
            if let Some(first) = pending.next() {
                if let Some(original) = &self.original
                    && *original == (record.start..record.end)
                    && independent_hole(first)
                    && pending.all(independent_hole)
                    && holes.len() < MAX_HOLES
                {
                    if holes.last() != Some(original) {
                        holes.push(original.clone());
                    }
                } else {
                    *self.holes = None;
                }
            }
        }
        self.owed.owe(source, record, derived);
    }

    fn finish_replay(&mut self, ledger: &LedgerState) -> ReplaySummary {
        self.owed.finish_replay(ledger)
    }
}

impl Backfill {
    fn ready_to_certify(&self, deriver: &mut UnitDeriver) -> bool {
        if self.replay_ends.is_empty() {
            return deriver.ready_to_certify(&self.source);
        }
        let projection = deriver.restart_projection();
        if !projection.closed_at(&source_key(&self.source), self.through)
            || !self
                .replay_ends
                .iter()
                .all(|id| projection.applied.contains(id))
        {
            return false;
        }
        let restart = std::mem::take(projection);
        let ready = deriver.ready_to_certify(&self.source);
        *deriver.restart_projection() = restart;
        ready
    }
}

impl<B: BindingEvents> Sources<B> {
    fn replay_ends(
        &self,
        store: &ChannelStore,
        deriver: &mut UnitDeriver,
        source: &SourceId,
        bindings: Option<&[BindingEvent]>,
    ) -> Result<Vec<String>, WriterAlarm> {
        let (Some(cursor), Some(bindings)) = (store.cursor(source), bindings) else {
            return Ok(Vec::new());
        };
        if !deriver
            .restart_projection()
            .cuts(source, cursor.captured_through)
            .is_empty()
        {
            return Ok(Vec::new());
        }
        let binding = SourceBinding {
            channel_id: self.channel,
            provider: self.provider,
            source: source.clone(),
        };
        let mut ids = Vec::new();
        for end in store.durable_restart_ends().map_err(halt)? {
            if end.provider == self.provider && same_file(&end.source, source) {
                if end.cutoff > cursor.captured_through
                    || !bindings
                        .iter()
                        .any(|event| scope_matches(&end, event, &binding))
                {
                    return Ok(Vec::new());
                }
                ids.push(end.end_id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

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
            replay.replay_branch("deferred", 0);
            replay.backfill_branch("deferred", 1);
            return Ok(false);
        }
        let projection = deriver.replay_projection();
        let needs_history = deriver.requires_source_history(source.0);
        let ends = if needs_history {
            self.replay_ends(store, deriver, source.0, bindings)?
        } else {
            Vec::new()
        };
        let (candidate, scope) = if needs_history && ends.is_empty() {
            (None, None)
        } else {
            self.replay_scopes(source.0, projection, Some(store))
        };
        let full_reason = if needs_history {
            "requires_source_history"
        } else if candidate.is_some() {
            "descendant_needs_history"
        } else {
            "scope_unresolved"
        };
        if !needs_history
            && let Some(scope) = scope
            && let Some(captured) = store.settled_retired_capture(source.0, scope)
        {
            self.finish_source(store, deriver, owed, source.0, bindings)?;
            replay.replay_branch("retired_proof", 0);
            replay.backfill_branch("retired_proof", 1);
            return Ok(captured);
        }
        replay.costs.sources += 1;
        let mut holes = candidate.map(|_| Vec::new());
        let before = replay.records;
        let (mut captured_any, mut settled) = (false, false);
        let records = &mut replay.records;
        let derive = &mut replay.costs.derive;
        replay.costs.spool_calls += 1;
        let route = (self.channel, self.provider);
        let mut restore_ends = !ends.is_empty();
        let mut visit = |frame, identity_version, ledger: &LedgerState, pass: ReplayPass| {
            if restore_ends && matches!(pass, ReplayPass::Proof { .. }) {
                deriver
                    .restart_projection()
                    .applied
                    .extend(ends.iter().cloned());
                restore_ends = false;
            }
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
                let mut output = ReplayOwe {
                    owed: &mut *owed,
                    ledger,
                    original: Some(original),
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
                if matches!(
                    pass,
                    ReplayPass::Proof {
                        skipped_suffix: true
                    }
                ) {
                    deriver.close_turn(source.0);
                }
            });
        };
        let result = add_elapsed(&mut replay.costs.spool, || match scope {
            Some(scope) => store
                .for_each_replay_frame(
                    source.0,
                    ReplayContext { scope, ends: &ends },
                    |frame, version, in_prefix| match frame {
                        SpoolFrame::Record(record) => {
                            UnitDeriver::independent_replay_tail(route, record, version, in_prefix)
                        }
                        SpoolFrame::Skipped { .. } => true,
                    },
                    &mut visit,
                )
                .map(|(captured, decision)| {
                    let reason = match decision {
                        ReplayDecision::Proof => "proof_tail",
                        ReplayDecision::MissingProof | ReplayDecision::IncompatibleProof
                            if needs_history =>
                        {
                            "requires_source_history"
                        }
                        ReplayDecision::MissingProof => "missing_proof",
                        ReplayDecision::LedgerBlocked => "ledger_blocked",
                        ReplayDecision::IncompatibleProof => "incompatible_proof",
                        ReplayDecision::DependentTail => "dependent_tail",
                    };
                    (captured, matches!(decision, ReplayDecision::Proof), reason)
                }),
            None => store
                .for_each_frame_with_ledger(source.0, |frame, version, ledger| {
                    visit(frame, version, ledger, ReplayPass::Full)
                })
                .map(|()| (false, false, full_reason)),
        });
        let (certified_capture, skipped, reason) = match result {
            Ok(result) => result,
            Err(error) => {
                replay.replay_branch("replay_error", replay.records - before);
                return Err(halted("spool replay")(error));
            }
        };
        replay.replay_branch(reason, replay.records - before);
        if skipped && restore_ends {
            deriver
                .restart_projection()
                .applied
                .extend(ends.iter().cloned());
        }
        let mut output = ReplayOwe {
            owed,
            ledger: store.ledger(),
            original: None,
            holes: &mut holes,
            settled: &mut settled,
        };
        let finished = self.finish_source(store, deriver, &mut output, source.0, bindings)?;
        let rejection = match (candidate, holes, finished, store.cursor(source.0)) {
            (None, _, _, _) => full_reason,
            (_, None, _, _) => "non_independent_holes",
            (_, _, None, _) => "projection_unfinished",
            (_, _, _, None) => "missing_source",
            (_, _, Some(through), Some(cursor)) if through != cursor.captured_through => {
                "projection_unfinished"
            }
            (_, _, _, _) if !skipped && !captured_any => "empty_replay",
            (_, Some(holes), _, Some(cursor))
                if skipped && ends.is_empty() && (!cursor.retired || !holes.is_empty()) =>
            {
                "partial_proof"
            }
            (Some(scope), Some(holes), Some(through), Some(cursor)) => {
                let candidate = Backfill {
                    source: source.0.clone(),
                    scope,
                    replay_ends: ends,
                    holes,
                    settled,
                    full_replay: !skipped,
                    through,
                    prefix_hash: cursor.prefix_hash.clone(),
                };
                if candidate.ready_to_certify(deriver) {
                    replay.backfill.push(candidate);
                    return Ok(captured_any || certified_capture);
                }
                "projection_unready"
            }
        };
        replay.backfill_branch(rejection, 1);
        Ok(captured_any || certified_capture)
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

    fn replay_scopes(
        &self,
        source: &SourceId,
        projection: u8,
        store: Option<&ChannelStore>,
    ) -> (Option<ReplayScope>, Option<ReplayScope>) {
        let Some(scope) = self.boundary_scope(source, projection) else {
            return (None, None);
        };
        if let Some(link) = self.rotation.link(source)
            && let Some(parent) = &link.parent
        {
            if store.is_some_and(|s| self.retired_fork_certified(s, link)) {
                return (Some(scope), Some(scope));
            }
            if !self.lineage.contains_key(&source_key(parent)) {
                return (None, None);
            }
        }
        let needed_by_fork = self.rotation.links.values().any(|link| {
            link.spool_parents().any(|parent| parent == source)
                && !store.is_some_and(|s| self.retired_fork_certified(s, link))
        });
        (Some(scope), (!needed_by_fork).then_some(scope))
    }

    pub(in crate::services::tui_o::writer) fn replay_scope(
        &self,
        source: &SourceId,
        projection: u8,
        store: Option<&ChannelStore>,
    ) -> Option<ReplayScope> {
        self.replay_scopes(source, projection, store).1
    }

    pub(in crate::services::tui_o::writer::rotation) fn backfill_replayed(
        &self,
        store: &mut ChannelStore,
        deriver: &mut UnitDeriver,
        replay: &mut ResumeReplay,
    ) -> Result<(), WriterAlarm> {
        let mut candidates = std::mem::take(&mut replay.backfill);
        while !candidates.is_empty() {
            let pending: HashSet<_> = candidates
                .iter()
                .map(|candidate| &candidate.source)
                .collect();
            let parents: HashSet<_> = self
                .rotation
                .links
                .values()
                .filter(|link| pending.contains(&link.source))
                .flat_map(SourceLink::spool_parents)
                .cloned()
                .collect();
            let (ready, waiting): (Vec<_>, Vec<_>) = candidates
                .into_iter()
                .partition(|candidate| !parents.contains(&candidate.source));
            if ready.is_empty() {
                replay.backfill_branch("dependency_cycle", waiting.len());
                break;
            }
            for candidate in ready {
                let reason = self.backfill_candidate(store, deriver, candidate)?;
                replay.backfill_branch(reason, 1);
            }
            candidates = waiting;
        }
        Ok(())
    }

    fn backfill_candidate(
        &self,
        store: &mut ChannelStore,
        deriver: &mut UnitDeriver,
        candidate: Backfill,
    ) -> Result<&'static str, WriterAlarm> {
        let source = &candidate.source;
        if self.replay_scope(source, deriver.replay_projection(), Some(store))
            != Some(candidate.scope)
        {
            return Ok("scope_not_revalidated");
        }
        if !candidate.ready_to_certify(deriver) {
            return Ok("projection_unready");
        }
        let Some(cursor) = store.cursor(source) else {
            return Ok("missing_source");
        };
        if cursor.captured_through != candidate.through
            || cursor.prefix_hash != candidate.prefix_hash
        {
            return Ok("cursor_changed");
        }
        let eligible = cursor.retired
            || if self.current.historical(source) {
                deriver.replay_closed_at(&source_key(source), cursor.captured_through)
            } else {
                candidate.settled || (!candidate.full_replay && !candidate.replay_ends.is_empty())
            };
        if !eligible {
            return Ok("active_unsettled");
        }
        let decision = store
            .backfill_replay(
                source,
                ReplayContext {
                    scope: candidate.scope,
                    ends: &candidate.replay_ends,
                },
                &candidate.holes,
                candidate.full_replay,
            )
            .map_err(halted("settled replay backfill"))?;
        Ok(match decision {
            BackfillDecision::Saved => "saved",
            BackfillDecision::LedgerBlocked => "ledger_blocked",
            BackfillDecision::MissingSource => "missing_source",
            BackfillDecision::CurrentProof => "current_proof",
            BackfillDecision::NotCertifiable => "not_certifiable",
        })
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
            || !missing_reader(reader)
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
        match self.rotation.links.get(key) {
            None => Some((0, 0)),
            Some(link) if link.parent.is_none() => link.spool_gc_start(),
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
