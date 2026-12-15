//! Notice debt is durable independently of raw retention and the FIFO Body path.

use super::super::input_notices::admission::{NoticeRefusal, admit_notice};
use super::super::pieces::PieceWork;
use super::super::progress::NoticePendingProgress;
use super::super::reply_anchor::ReplyRef;
use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, SourceId, UnitKind};
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::ledger::exclusion_reason::INPUT_NOTICE_MIGRATION_FLOOR;
use crate::services::tui_o::store::ledger::input_notices::{
    MigrationHistory, MigrationSnapshot, MigrationSource, NoticeEntry, NoticeEvidence,
    RetainedNoticeEvidence,
};
use sha2::Digest;

#[cfg(any(test, feature = "test-support"))]
thread_local! { pub static EVALUATIONS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) }; }
#[cfg(any(test, feature = "test-support"))]
thread_local! { pub static PENDING_PROBES: std::cell::RefCell<(usize, Vec<UnitKey>)> = const { std::cell::RefCell::new((0, Vec::new())) }; }
fn probed<T>(value: T) -> T {
    #[cfg(any(test, feature = "test-support"))]
    PENDING_PROBES.with(|p| p.borrow_mut().0 += 1);
    value
}

fn notice(item: &Derived) -> Option<&PieceWork> {
    match item {
        Derived::Piece(piece) if piece.unit_key.kind == UnitKind::InputNotice => Some(piece),
        _ => None,
    }
}
fn covers(kept: &RetainedNoticeEvidence, next: &NoticeEvidence) -> bool {
    // The projection derived next.prompt from these bytes with the same extractor as validation.
    kept.same_record(&next.raw_record)
        && (next.prompt.is_none() || kept.has_prompt())
        && next
            .prompt_sha256
            .as_ref()
            .is_none_or(|v| kept.prompt_sha256.as_ref() == Some(v))
        && next
            .unit_key
            .as_ref()
            .is_none_or(|v| kept.unit_key.as_ref() == Some(v))
        && next.payload.as_ref().is_none_or(|v| kept.same_payload(v))
        && next
            .origin
            .as_ref()
            .is_none_or(|v| kept.origin.as_ref() == Some(v))
}
/// The newest Discord ID a message created at `at` can carry, so later notices fall above it.
fn snowflake_ceiling(at: chrono::DateTime<chrono::Utc>) -> u64 {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let ms = u64::try_from(at.timestamp_millis() - DISCORD_EPOCH_MS).unwrap_or(0);
    (ms << 22) | ((1 << 22) - 1)
}
/// Every cursor and source bound past the checkpoint, live ones to their file end and retired ones
/// only to their cursor so a replayed spool stays below the floor, with the legacy history bounds.
fn frozen_cohort(
    store: &crate::services::tui_o::store::ChannelStore,
    bound: &[super::super::binding::BindingEvent],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<MigrationSnapshot, String> {
    use super::super::binding::{BindingRecord, BindingTarget};
    let checkpoint = (store.binding_checkpoint())
        .map_err(|error| format!("input notice migration checkpoint: {error:?}"))?;
    let checkpoint = store.init().binding_floor(checkpoint).unwrap_or(0);
    let mut frozen: Vec<(SourceId, u64, String, bool)> = (store.cursors())
        .map(|cursor| {
            let at = (cursor.captured_through, cursor.prefix_hash.clone());
            (cursor.source.clone(), at.0, at.1, cursor.retired)
        })
        .collect();
    // A source bound before the freeze but not attached yet starts where its attach will start.
    for event in bound {
        let source = match &event.record {
            BindingRecord::Bound {
                new: BindingTarget::Source(source),
                ..
            }
            | BindingRecord::Resolved { source, .. } => source,
            _ => continue,
        };
        if frozen.iter().any(|(known, ..)| known == source) {
            continue;
        }
        frozen.push((
            source.clone(),
            0,
            hex::encode(sha2::Sha256::digest(b"")),
            false,
        ));
    }
    let mut sources = Vec::new();
    for (source, lower, prefix_hash, retired) in frozen {
        let upper = if retired {
            lower
        } else {
            match std::fs::metadata(&source.path) {
                Ok(meta) => meta.len().max(lower),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => lower,
                Err(error) => return Err(format!("input notice migration source: {error}")),
            }
        };
        sources.push(MigrationSource {
            source,
            lower,
            upper,
            prefix_hash,
        });
    }
    // Legacy hook notices could precede their native row by a whole queued turn, so only the
    // era's first anchor bounds them from below.
    let lower = store.init().initial_anchor;
    Ok(MigrationSnapshot {
        sources,
        binding_checkpoint: bound.last().map_or(checkpoint, |event| event.seq),
        history: MigrationHistory::Fixed {
            lower,
            upper: snowflake_ceiling(now).max(lower),
        },
    })
}
impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    /// Freezes the legacy cohort once, before resume can capture past the old cursors; `false`
    /// holds resume, until a later poll reads the binding log or for good once the writer stopped.
    pub(super) fn start_notice_migration(&mut self) -> bool {
        if !self.deriver.input_notices_enabled()
            || self.writer.is_stopped()
            || self
                .writer
                .store()
                .ledger()
                .input_notices()
                .migration
                .is_some()
        {
            return !self.writer.is_stopped();
        }
        let now = self.utc_now();
        let store = self.writer.store();
        let read = store.binding_checkpoint().ok().flatten();
        let checkpoint = store.init().binding_floor(read);
        let channel = self.writer.channel();
        let bound = match self
            .bindings
            .binding_events_since(channel, checkpoint.unwrap_or(0))
        {
            Ok(bound) => bound,
            Err(detail) => {
                let alarm = WriterAlarm::BindingLogUnavailable { checkpoint, detail };
                self.writer.alarm(alarm);
                return false;
            }
        };
        let snapshot = match frozen_cohort(self.writer.store(), &bound, now) {
            Ok(snapshot) => snapshot,
            Err(detail) => {
                self.writer.stop(WriterAlarm::Halted { detail });
                return false;
            }
        };
        let entry = Box::new(NoticeEntry::MigrationStarted { snapshot });
        self.writer
            .record(LedgerEntry::InputNotice { entry })
            .is_ok()
    }

    // Settle only the unprepared piece derived from this exact below-floor record.
    fn exclude_floored_notice(&mut self, evidence: &NoticeEvidence) -> Result<(), Step> {
        if !super::super::input_notices::evidence::has_frozen_record_boundary(
            self.writer.store().ledger().input_notices(),
            evidence,
        ) {
            return Ok(());
        }
        let key = self
            .owed
            .iter()
            .filter_map(notice)
            .find(|piece| {
                piece.index == 0
                    && piece.unit_key.channel_id == self.writer.channel()
                    && evidence.unit_key.as_ref() == Some(&piece.unit_key)
                    && evidence.payload.as_ref() == Some(&piece.payload)
                    && evidence.origin.as_ref() == piece.notice_origin.as_ref()
                    && evidence
                        .origin
                        .as_ref()
                        .is_some_and(|origin| origin.record == evidence.record)
            })
            .map(|piece| piece.unit_key.clone());
        if let Some(unit_key) = key
            && self
                .writer
                .store()
                .ledger()
                .latest_piece(&unit_key, 0)
                .is_none()
            && self.writer.store().ledger().excluded(&unit_key).is_none()
        {
            self.writer.record(LedgerEntry::Excluded {
                unit_key,
                reason: INPUT_NOTICE_MIGRATION_FLOOR.into(),
            })?;
        }
        Ok(())
    }

    pub(super) fn persist_notice_evidence(&mut self) -> Vec<UnitKey> {
        let refreshed = std::mem::take(&mut self.sources.refreshed);
        let remap = |source: &mut SourceId| {
            for (old, new) in &refreshed {
                if source == old {
                    source.clone_from(new);
                }
            }
        };
        if !refreshed.is_empty() {
            for piece in self.owed.iter_mut().filter_map(|item| match item {
                Derived::Piece(piece) => Some(piece),
                _ => None,
            }) {
                if let Some(origin) = &mut piece.notice_origin {
                    remap(&mut origin.record.source);
                }
                if let Some(
                    ReplyRef::At(at)
                    | ReplyRef::Progress(Some(at))
                    | ReplyRef::Thinking(Some(at), _),
                ) = &mut piece.reply
                {
                    remap(&mut at.source);
                }
            }
            self.writer.notice_owners = Default::default();
            self.writer.notice_cache = Default::default();
            self.writer.notice_pending.clear();
        }
        if !self.deriver.input_notices_enabled() || self.writer.is_stopped() {
            return Vec::new();
        }
        let mut fresh = Vec::new();
        for mut evidence in self.deriver.take_notice_evidence() {
            remap(&mut evidence.record.source);
            if let Some(origin) = &mut evidence.origin {
                remap(&mut origin.record.source);
            }
            if super::super::input_notices::evidence::before_migration_floor(
                self.writer.store().ledger().input_notices(),
                &evidence.record,
                &evidence.raw_record,
                evidence.origin.as_deref(),
            ) {
                if self.exclude_floored_notice(&evidence).is_err() {
                    break;
                }
                continue;
            }
            if let Some(key) = &evidence.unit_key {
                fresh.push(key.clone());
            }
            let id = (
                evidence.record.source.clone(),
                evidence.record.start,
                evidence.record.end,
            );
            if let Some(kept) = self
                .writer
                .store()
                .ledger()
                .input_notices()
                .evidence
                .get(&id)
            {
                if kept.same_record(&evidence.raw_record) && kept.has_payload() {
                    evidence.payload = kept.payload.clone();
                }
                if covers(kept, &evidence) {
                    continue;
                }
            }
            if self
                .writer
                .record(LedgerEntry::InputNotice {
                    entry: Box::new(NoticeEntry::Materialized {
                        evidence: Box::new(evidence),
                    }),
                })
                .is_err()
            {
                break;
            }
        }
        if !fresh.is_empty() {
            let state = self.writer.store().ledger().input_notices();
            // Queued replay pieces must use the same persisted rendering as their evidence.
            for item in &mut self.owed {
                if let Derived::Piece(piece) = item
                    && let Some(origin) = &piece.notice_origin
                    && let Some(kept) = state.evidence.get(&(
                        origin.record.source.clone(),
                        origin.record.start,
                        origin.record.end,
                    ))
                    && kept.unit_key.as_ref() == Some(&piece.unit_key)
                    && kept.origin.as_ref() == Some(origin)
                    && let Some(payload) = &kept.payload
                {
                    piece.payload.clone_from(payload);
                }
            }
        }
        fresh
    }

    pub(super) async fn prepare_notices(
        &mut self,
        fresh: &[UnitKey],
        native: Option<&super::native_input::NativePort>,
    ) {
        #[cfg(not(unix))]
        let _ = native;
        if !self.deriver.input_notices_enabled() || self.writer.is_stopped() {
            return;
        }
        let changed = self.changed_notices();
        if changed.is_empty() {
            return;
        }
        // Hash lookups keep membership linear in the replayed notices; `pending` keeps its order.
        let fresh: HashSet<&UnitKey> = fresh.iter().collect();
        let owed: Vec<&UnitKey> = (self.owed.iter().filter_map(notice))
            .map(|p| &p.unit_key)
            .filter(|key| !probed(fresh.contains(key)))
            .collect();
        let mut seen: HashSet<&UnitKey> = owed.iter().copied().collect();
        let mut pending: Vec<UnitKey> = owed.into_iter().cloned().collect();
        let ledger = self.writer.store().ledger();
        let state = ledger.input_notices();
        for key in state.evidence.values().filter_map(|e| e.unit_key.as_ref()) {
            if ledger.latest_piece(key, 0).is_some() && probed(seen.insert(key)) {
                pending.push(key.clone());
            }
        }
        #[cfg(any(test, feature = "test-support"))]
        PENDING_PROBES.with(|p| p.borrow_mut().1.clone_from(&pending));
        let evidence = state
            .evidence
            .iter()
            .filter(|(id, e)| changed.contains(*id) && !state.terminal(ledger, id, e))
            .map(|(_, e)| {
                #[cfg(any(test, feature = "test-support"))]
                EVALUATIONS.with(|c| {
                    let (work, logs) = c.get();
                    c.set((work + 1, logs));
                });
                e.clone().into_materialized()
            })
            .collect::<Result<Vec<_>, _>>();
        let mut evidence = match evidence {
            Ok(evidence) => evidence,
            Err(detail) => {
                self.writer.stop(WriterAlarm::LedgerViolation { detail });
                return;
            }
        };
        evidence.retain(|e| !self.settle_notice(e));
        if self.writer.is_stopped() {
            return;
        }
        for evidence in &mut evidence {
            let record = CapturedRecord {
                start: evidence.record.start,
                end: evidence.record.end,
                line: evidence.raw_record.clone(),
            };
            if evidence.origin.is_none()
                && let Ok(origin) = self.sources.notice_origin(&evidence.record.source, &record)
            {
                evidence.origin = Some(Box::new(origin));
                if self
                    .writer
                    .record(LedgerEntry::InputNotice {
                        entry: Box::new(NoticeEntry::Materialized {
                            evidence: Box::new(evidence.clone()),
                        }),
                    })
                    .is_err()
                {
                    return;
                }
            }
        }
        let mut owners = std::mem::take(&mut self.writer.notice_owners);
        {
            let store = self.writer.store();
            #[cfg(unix)]
            let lookup = |origin: &_, stamp: &_, consumed: &_| {
                super::super::input_notices::absorption::authenticated_proofs(
                    store,
                    &self.sources,
                    origin,
                    stamp,
                    consumed,
                    native,
                )
            };
            #[cfg(unix)]
            owners.refresh(store, Some(&lookup));
            #[cfg(not(unix))]
            owners.refresh(store, None);
        }
        let mut cache = std::mem::take(&mut self.writer.notice_cache);
        cache.track_contexts(
            &owners,
            &changed,
            self.writer.store().ledger().input_notices(),
        );
        self.writer.notice_cache = cache;
        self.writer.notice_owners = owners;
        let mut eligible = Vec::new();
        let mut deferred: Vec<_> = self
            .writer
            .store()
            .ledger()
            .input_notices()
            .evidence
            .iter()
            .filter(|(id, _)| !changed.contains(*id))
            .filter_map(|(_, e)| e.unit_key.clone())
            .collect();
        for evidence in evidence {
            if self.settle_notice(&evidence) {
                continue;
            }
            if self.writer.is_stopped() {
                return;
            }
            let id = (
                evidence.record.source.clone(),
                evidence.record.start,
                evidence.record.end,
            );
            if self
                .writer
                .store()
                .ledger()
                .input_notices()
                .unresolved
                .contains_key(&id)
            {
                self.defer_notice(id, "migration_unresolved", false);
                continue;
            }
            let command_row_uuid = evidence.command_row_uuid();
            let (Some(unit_key), Some(payload), Some(origin)) =
                (evidence.unit_key, evidence.payload, evidence.origin)
            else {
                self.defer_notice(id, "incomplete_evidence", false);
                continue;
            };
            let piece = PieceWork {
                tool_card_members: Vec::new(),
                output_origin: None,
                unit_key,
                payload,
                index: 0,
                notice_origin: Some(origin),
                reply: None,
            };
            let owners = std::mem::take(&mut self.writer.notice_owners);
            let native = self.writer.native_notices.clone();
            let admission = admit_notice(
                &piece,
                self.writer.store(),
                Some(&owners),
                native.as_ref(),
                |_| (),
            );
            self.writer.notice_owners = owners;
            match admission {
                Ok(()) => {
                    if let Some((_, since)) = self.writer.notice_pending.get_mut(&id) {
                        *since = None;
                    }
                    eligible.push(piece);
                }
                Err(NoticeRefusal::Store(detail)) => {
                    self.writer.stop(WriterAlarm::Halted { detail });
                    return;
                }
                Err(NoticeRefusal::Violation(detail)) => {
                    self.writer.stop(WriterAlarm::LedgerViolation { detail });
                    return;
                }
                Err(NoticeRefusal::OwnershipPending) => {
                    let receipt_uuid = command_row_uuid
                        .as_deref()
                        .unwrap_or(&piece.unit_key.native_key);
                    let reason = match self.writer.notice_owners.decision(piece.notice_origin.as_deref().unwrap(),
                        receipt_uuid, evidence.prompt.as_deref().unwrap_or("")) {
                        crate::services::tui_input::human_frame::history::notice_owner::Decision::Pending(reason) => reason,
                        _ => "ownership_pending",
                    };
                    self.defer_notice(id, reason, true);
                    deferred.push(piece.unit_key);
                }
                Err(NoticeRefusal::Busy) => self.defer_notice(id, "authority_busy", false),
                Err(NoticeRefusal::Withheld(reason)) => {
                    if self
                        .writer
                        .store()
                        .ledger()
                        .input_notice_settled(&piece.unit_key)
                    {
                        self.writer.notice_pending.remove(&id);
                    } else {
                        self.defer_notice(id, &reason, false);
                    }
                }
            }
        }

        let complete = {
            let store = self.writer.store();
            store
                .ledger()
                .input_notices()
                .migration
                .as_ref()
                .is_some_and(|snapshot| {
                    snapshot.sources.iter().all(|s| {
                        store
                            .cursor(&s.source)
                            .is_some_and(|c| c.captured_through >= s.upper)
                    })
                })
        };
        eligible.sort_by_key(|piece| {
            piece
                .notice_origin
                .as_ref()
                .map(|origin| (origin.binding_seq, origin.record.start))
        });
        let keys: Vec<_> = eligible.iter().map(|p| p.unit_key.clone()).collect();
        let Ok(ready) = self
            .writer
            .reconcile_notice_migration(complete, &pending, &keys, &deferred)
            .await
        else {
            return;
        };
        let ledger = self.writer.store().ledger();
        self.owed.retain(|item| {
            notice(item).is_none_or(|p| {
                let touched = p.notice_origin.as_ref().is_none_or(|o| {
                    changed.contains(&(o.record.source.clone(), o.record.start, o.record.end))
                });
                (!touched || ready.contains(&p.unit_key))
                    && !ledger.input_notice_settled(&p.unit_key)
            })
        });
        let mut queued: HashSet<_> = self
            .owed
            .iter()
            .filter_map(notice)
            .map(|p| p.unit_key.clone())
            .collect();
        for piece in eligible {
            if ready.contains(&piece.unit_key)
                && !ledger.input_notice_settled(&piece.unit_key)
                && queued.insert(piece.unit_key.clone())
            {
                self.owed.push_back(Derived::Piece(piece));
            }
        }
        self.writer
            .notice_missing
            .retain(|key| queued.contains(key));
    }

    fn defer_notice(&mut self, id: (SourceId, u64, u64), reason: &str, ownership_pending: bool) {
        if reason != "registration_source_mismatch" {
            let transient = self.writer.notice_owners.transient(&id.0);
            self.writer.notice_cache.retry(&id, transient);
        }
        let previous = self
            .writer
            .notice_pending
            .get(&id)
            .and_then(|(_, since)| *since);
        let since = ownership_pending.then(|| previous.unwrap_or_else(tokio::time::Instant::now));
        if self
            .writer
            .notice_pending
            .insert(id.clone(), (reason.into(), since))
            .is_none()
        {
            #[cfg(any(test, feature = "test-support"))]
            EVALUATIONS.with(|c| {
                let (work, logs) = c.get();
                c.set((work, logs + 1));
            });
            let channel = self.writer.channel();
            let key = self
                .writer
                .store()
                .ledger()
                .input_notices()
                .evidence
                .get(&id)
                .and_then(|evidence| evidence.unit_key.as_ref());
            let key_hash = key.map(crate::services::tui_o::writer::diagnostics::key_hash);
            tracing::info!(
                channel,
                obs = "writer_wait",
                record = ?id,
                unit_kind = ?UnitKind::InputNotice,
                native_key_sha256 = key_hash.as_deref(),
                piece_index = 0,
                source_session = %id.0.session_id,
                record_start = id.1,
                record_end = id.2,
                reason,
                ownership_pending,
                "[tui_o] input notice remains pending"
            );
        }
    }

    pub(super) fn notice_debt_extra(&mut self) -> usize {
        self.notice_debt(true)
    }

    /// The debt a delivery can still settle; a migration verdict stays audited in the ledger only,
    /// so it neither reads as a delivery stall nor holds a source the verdict no longer needs.
    pub(super) fn notice_debt_open(&mut self) -> usize {
        self.notice_debt(false)
    }

    fn notice_debt(&mut self, migration: bool) -> usize {
        if !self.deriver.input_notices_enabled() {
            return 0;
        }
        let queued: HashSet<_> = self
            .owed
            .iter()
            .filter_map(notice)
            .map(|p| p.unit_key.clone())
            .collect();
        let ledger = self.writer.store().ledger();
        let mut counted = queued;
        let state = ledger.input_notices();
        (state.evidence.iter())
            .filter(|(id, e)| {
                !state.terminal(ledger, id, e) && (migration || !state.unresolved.contains_key(*id))
            })
            .map(|(_, e)| e)
            .filter(|e| match &e.unit_key {
                Some(key) => !ledger.input_notice_settled(key) && counted.insert(key.clone()),
                None => true,
            })
            .count()
    }

    pub(super) fn notice_raw_independent(&mut self) -> bool {
        if !self.deriver.input_notices_enabled() {
            return self.owed.is_empty();
        }
        let ledger = self.writer.store().ledger();
        self.owed.iter().all(|item| {
            notice(item).is_some_and(|piece| {
                piece.notice_origin.as_ref().is_some_and(|origin| {
                    let id = (
                        origin.record.source.clone(),
                        origin.record.start,
                        origin.record.end,
                    );
                    ledger.input_notices().evidence.get(&id).is_some_and(|e| {
                        e.unit_key.as_ref() == Some(&piece.unit_key)
                            && e.same_payload(&piece.payload)
                            && e.origin.as_ref() == Some(origin)
                    })
                })
            })
        })
    }

    pub(super) fn notice_only_owed(&self) -> bool {
        if !self.deriver.input_notices_enabled() {
            return self.owed.is_empty();
        }
        self.owed.iter().all(|item| notice(item).is_some())
    }
}

// Test seams for the notice tests mounted in the discord-layer test host.
#[cfg(any(test, feature = "test-support"))]
impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink, B: BindingEvents> Actor<P, L, A, B> {
    pub fn persist_notice_evidence_for_test(&mut self) -> Vec<UnitKey> {
        self.persist_notice_evidence()
    }

    pub async fn prepare_notices_for_test(&mut self, fresh: &[UnitKey]) {
        self.prepare_notices(fresh, None).await;
    }

    pub fn notice_debt_extra_for_test(&mut self) -> usize {
        self.notice_debt_extra()
    }
}

impl<P, L, A> ChannelWriter<P, L, A> {
    pub(super) fn notice_ownership_pending(&self, piece: &PieceWork) -> bool {
        piece.unit_key.kind == UnitKind::InputNotice
            && piece.notice_origin.as_deref().is_some_and(|origin| {
                let record = &origin.record;
                self.notice_pending
                    .get(&(record.source.clone(), record.start, record.end))
                    .is_some_and(|(_, since)| since.is_some())
            })
    }

    pub(super) fn notice_pending_progress(&self) -> NoticePendingProgress {
        let mut progress = NoticePendingProgress::default();
        for since in self.notice_pending.values().filter_map(|(_, since)| *since) {
            progress.count += 1;
            progress.oldest_since = Some(progress.oldest_since.map_or(since, |old| old.min(since)));
        }
        progress
    }
}
