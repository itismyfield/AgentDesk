//! Verified rotated sources drain their retained descriptor under historical ownership.

use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION};

fn parent_ready(deriver: &mut UnitDeriver, link: Option<&SourceLink>) -> bool {
    link.and_then(|link| link.parent.as_ref())
        .is_none_or(|parent| deriver.restart_projection().ready(parent, None))
}

pub(super) fn partial_spool(store: &ChannelStore, parent: &SourceId) -> bool {
    store
        .ledger()
        .gc_through(parent)
        .is_some_and(|from| from != 0)
        || store
            .init()
            .sources
            .iter()
            .any(|init| init.source_id == *parent && init.delivery_start > 0)
}

impl<B: BindingEvents> Sources<B> {
    pub(super) fn retired_fork_certified(&self, store: &ChannelStore, link: &SourceLink) -> bool {
        link.parent.is_some()
            && store.cursor(&link.source).is_some_and(|c| c.retired)
            && self
                .boundary_scope(&link.source, self.replay_projection)
                .is_some_and(|scope| store.settled_replay_complete(&link.source, scope))
    }

    pub(super) fn lineage_needs_file(&self, store: &ChannelStore, parent: &SourceId) -> bool {
        self.native.is_some()
            && partial_spool(store, parent)
            && self.rotation.links.iter().any(|(key, link)| {
                (link.parent.as_ref() == Some(parent)
                    && self.lineage_parent(key).is_some()
                    && !self.retired_fork_certified(store, link))
                    || (matches!(link.boundary, Boundary::Pending { .. })
                        && link
                            .hot_candidate
                            .as_ref()
                            .is_some_and(|hot| &hot.parent == parent)
                        && store
                            .cursor(&link.source)
                            .is_some_and(|child| !child.retired))
            })
    }

    pub(super) fn verified_spooled_prefix(
        &self,
        store: &mut ChannelStore,
        parent: &SourceId,
        through: u64,
        hash: &str,
        cuts: &[u64],
    ) -> Option<Lineage> {
        if partial_spool(store, parent) {
            return None;
        }
        fork_lineage::verified_spool(self.provider, through, hash, cuts, |observe| {
            let mut skipped = false;
            let read = store.for_each_frame(parent, |frame, _| match frame {
                SpoolFrame::Record(record) => observe(record),
                SpoolFrame::Skipped { start, .. } => skipped |= start < through,
            });
            read.is_ok() && !skipped
        })
    }

    pub(super) fn capture_one<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        index: usize,
    ) -> Result<(), WriterAlarm> {
        if self.reader_config.is_some() && self.readers[index].retired_watch.is_none() {
            let reader = &self.readers[index];
            if reader.capture.is_none() && (reader.drain_to.is_some() || reader.pending.is_some()) {
                return Err(halt(
                    "reader without an FD still holds a capture obligation",
                ));
            }
        }
        let verified = self.source_proven(index);
        let retained = verified && self.readers[index].rotated_at.is_some();
        let reader = &mut self.readers[index];
        let Some(capture) = reader
            .capture
            .as_mut()
            .filter(|_| reader.retired_watch.is_none())
        else {
            if self.reader_config.is_none() && reader.drain_to.is_some() {
                let source = reader.source.clone();
                if self
                    .finish_source(writer.store(), deriver, owed, &source, None)?
                    .is_some()
                {
                    self.readers[index].drain_to = None;
                }
            }
            return Ok(());
        };
        if !deriver
            .restart_projection()
            .ready(&reader.source, Some(capture))
            || !parent_ready(deriver, self.rotation.links.get(&reader.key))
        {
            return Ok(());
        }
        let retried = reader.pending.is_some();
        let batch = match reader.pending.take() {
            Some(batch) => batch,
            None => match if verified {
                capture.poll_verified(MAX_READ_BYTES, retained)
            } else {
                capture.poll(MAX_READ_BYTES)
            } {
                CaptureOutcome::Batch(batch) => batch,
                CaptureOutcome::Anomaly(anomaly) => {
                    let (kind, detail) = (anomaly.kind, anomaly.detail);
                    if kind == SourceAnomalyKind::Missing {
                        return if (!deriver.has_unsealed()
                            && self.retire_archived(writer, index)?)
                            || verified
                        {
                            Ok(())
                        } else if self.reader_config.is_some() {
                            self.cleanup_missing(writer, index, SystemTime::now())
                        } else {
                            Err(WriterAlarm::HaltedMissingSource {
                                source: self.readers[index].source.clone(),
                                detail: format!("source {kind:?}: {detail}"),
                            })
                        };
                    }
                    if verified && kind == SourceAnomalyKind::Replaced {
                        return Ok(());
                    }
                    // The file no longer holds the prefix this source's native seed was read from.
                    if matches!(
                        kind,
                        SourceAnomalyKind::Shrunk | SourceAnomalyKind::PrefixMismatch
                    ) && let Some(native) = &mut self.native
                    {
                        native.end(&self.readers[index].source);
                    }
                    return Err(halt(format!("source {kind:?}: {detail}")));
                }
            },
        };
        let at_end = capture.file_len().ok() == Some(capture.captured_through());
        let prefix_hash = capture.prefix_hash();
        let key = source_key(&batch.source);
        let store = writer.store();
        self.sync_parent(store, &key, deriver.restart_projection(), None)?;
        if !deriver
            .restart_projection()
            .ready(&batch.source, self.readers[index].capture.as_ref())
            || !parent_ready(deriver, self.rotation.links.get(&key))
            || self.retired_lineage_pending(store, &key)
        {
            if !batch.records.is_empty() {
                self.readers[index].pending = Some(batch);
            }
            return Ok(());
        }
        let reader = &mut self.readers[index];
        let first_capture = !reader.captured_any && !batch.records.is_empty();
        match store.append_spool(&batch, &prefix_hash) {
            Ok(()) => reader.captured_any |= !batch.records.is_empty(),
            Err(StoreError::SpoolFull) => {
                if !retried {
                    writer.alarm(WriterAlarm::SpoolFull);
                }
                reader.pending = Some(batch);
                return Ok(());
            }
            Err(error) => return Err(halt(format!("spool append: {error:?}"))),
        }
        if first_capture && self.reader_config.is_some() {
            for old in &mut self.readers {
                if self
                    .rotation
                    .successors
                    .get(&source_key(&old.source))
                    .is_some_and(|next| next.source == batch.source)
                {
                    old.quiet = None;
                }
            }
        }
        for record in &batch.records {
            self.owe(
                deriver,
                owed,
                &batch.source,
                record,
                crate::services::tui_o::shadow::IDENTITY_VERSION,
            );
        }
        let Some(through) = self.finish_source(store, deriver, owed, &batch.source, None)? else {
            return Ok(());
        };
        let reader = &mut self.readers[index];
        if !reader.drain_to.is_some_and(|end| through < end) {
            reader.drain_to = None;
        }
        if at_end {
            self.pend_at_end(&key, batch.captured_through);
        }
        Ok(())
    }

    pub(super) fn owe_frame(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: (&SourceId, &str),
        record: &CapturedRecord,
        context: (u32, Option<&[BindingEvent]>),
    ) {
        let start = self.owe_tails(deriver, owed, source, record.start, context, Some(record));
        if start == record.start {
            return self.owe_with_binding_log(deriver, owed, source, record, context, None);
        }
        if start < record.end {
            let rest = CapturedRecord {
                start,
                end: record.end,
                line: record.line[(start - record.start) as usize..].to_vec(),
            };
            self.owe_with_binding_log(deriver, owed, source, &rest, context, None);
        }
    }

    pub(super) fn finish_source(
        &mut self,
        store: &ChannelStore,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: &SourceId,
        bindings: Option<&[BindingEvent]>,
    ) -> Result<Option<u64>, WriterAlarm> {
        let capture = self
            .readers
            .iter()
            .find(|reader| &reader.source == source)
            .and_then(|reader| reader.capture.as_ref());
        if !deriver.restart_projection().ready(source, capture) {
            return Ok(None);
        }
        let cursor = store
            .cursor(source)
            .ok_or_else(|| halt("missing physical source cursor"))?;
        let key = source_key(source);
        Ok(Some(self.owe_tails(
            deriver,
            owed,
            (source, &key),
            cursor.captured_through,
            (IDENTITY_VERSION, bindings),
            None,
        )))
    }

    fn owe_tails(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        (source, key): (&SourceId, &str),
        mut start: u64,
        context: (u32, Option<&[BindingEvent]>),
        frame: Option<&CapturedRecord>,
    ) -> u64 {
        loop {
            owe_end(deriver, owed, (source, key), start);
            let Some((tail, origin)) = deriver.restart_projection().tail(source, start) else {
                break;
            };
            if let Some(frame) = frame {
                let offset = (start - frame.start) as usize;
                if frame.line.get(offset..offset + tail.line.len()) != Some(tail.line.as_slice()) {
                    owed.owe(
                        source,
                        frame,
                        vec![Derived::Blocked {
                            reason: "spool differs from physical range".into(),
                        }],
                    );
                    return frame.end;
                }
            }
            self.owe_tail(deriver, owed, (source, key), &tail, (context, Some(origin)));
            start = tail.end;
        }
        start
    }

    fn lineage_parent(&self, key: &str) -> Option<&SourceId> {
        let link = self.rotation.links.get(key)?;
        let parent = link.parent.as_ref()?;
        let wanted = match &link.boundary {
            Boundary::Undecided => true,
            Boundary::Owed { .. } => matches!(
                self.rotation.link(parent).map(|l| &l.boundary),
                None | Some(Boundary::Owed { .. })
            ),
            Boundary::Pending { .. } => false,
        };
        wanted.then_some(parent)
    }

    pub(in crate::services::tui_o::writer) fn retired_lineage_pending(
        &self,
        store: &ChannelStore,
        key: &str,
    ) -> bool {
        self.wait_for_lineage(store, key, false)
    }

    fn wait_for_lineage(&self, store: &ChannelStore, key: &str, needs_history: bool) -> bool {
        self.lineage_parent(key).is_some_and(|parent| {
            store.cursor(parent).is_some_and(|cursor| cursor.retired)
                && !self.lineage.contains_key(&source_key(parent))
                && (needs_history || !self.retired_fork_certified(store, &self.rotation.links[key]))
        })
    }

    pub(super) fn sync_parent(
        &mut self,
        store: &mut ChannelStore,
        key: &str,
        projection: &super::super::restart_end::Projection,
        boot: Option<&HashMap<String, (u64, String)>>,
    ) -> Result<(), WriterAlarm> {
        let Some(parent) = self.lineage_parent(key).cloned() else {
            return Ok(());
        };
        let link = &self.rotation.links[key];
        if !projection.needs_source_history(&link.source)
            && self.retired_fork_certified(store, link)
        {
            return Ok(());
        }
        let automatic = link.hot_candidate.is_some();
        let parent_key = source_key(&parent);
        let cached = self.lineage.remove(&parent_key);
        let cursor = store.cursor(&parent);
        let through = match boot {
            Some(consumed) => consumed.get(&parent_key).cloned(),
            None => cursor.map(|c| (c.captured_through, c.prefix_hash.clone())),
        };
        let retired = cursor.is_some_and(|c| c.retired);
        let live_parent =
            retired && boot.is_none() && self.native.is_some() && partial_spool(store, &parent);
        let synced = through.and_then(|(t, hash)| {
            let (t, hash) = projection.parent_prefix(&parent, t, hash)?;
            let cuts = projection.cuts(&parent, t);
            if retired {
                if live_parent {
                    return fork_lineage::verified(self.provider, &parent, t, &hash, &cuts);
                }
                cached
                    .filter(|cached| cached.matches_spool(t, &hash, &cuts))
                    .or_else(|| self.verified_spooled_prefix(store, &parent, t, &hash, &cuts))
            } else if automatic || !cuts.is_empty() {
                fork_lineage::verified(self.provider, &parent, t, &hash, &cuts)
            } else {
                fork_lineage::sync(cached, self.provider, &parent, t)
            }
        });
        if let Some(lineage) = synced {
            self.lineage.insert(parent_key, lineage);
        } else if live_parent && renumbered::source_missing(&parent) {
            return Err(renumbered::halt_if_missing(
                &parent,
                "fork replay requires the missing parent prefix",
            ));
        }
        Ok(())
    }

    pub(super) fn defer_replay(
        &mut self,
        store: &ChannelStore,
        deriver: &mut UnitDeriver,
        source: &SourceId,
    ) -> bool {
        let wait = self.refined.iter().any(|parent| {
            parent == source
                || self
                    .rotation
                    .successors
                    .get(&source_key(parent))
                    .is_some_and(|next| &next.source == source)
        }) || !deriver.restart_projection().ready(source, None)
            || !parent_ready(deriver, self.rotation.link(source))
            || self.wait_for_lineage(
                store,
                &source_key(source),
                deriver.requires_source_history(source),
            );
        if wait && !self.refined.contains(source) {
            self.refined.push(source.clone());
        }
        wait
    }

    pub(super) fn replay_boundary<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: &SourceId,
    ) -> Result<(), WriterAlarm> {
        let store = writer.store();
        let key = source_key(source);
        self.sync_parent(store, &key, deriver.restart_projection(), None)?;
        if self.native.is_some()
            && store.cursor(source).is_some_and(|c| c.retired)
            && self.lineage_parent(&key).is_some()
        {
            let mut replay = super::super::boot::ResumeReplay::new();
            self.replay_cursor(store, deriver, owed, (source, &key), &mut replay, None)?;
            owed.finish_replay(store.ledger());
            replay
                .backfill
                .retain(|candidate| candidate.holes.is_empty());
            return self.backfill_replayed(store, deriver, replay.backfill);
        }
        if self.defer_replay(store, deriver, source) {
            return Ok(());
        }
        if let Some(index) = self
            .readers
            .iter()
            .position(|reader| reader.capture.is_none() && &reader.source == source)
            && let Some(cursor) = store.cursor(source)
            && !cursor.retired
            && Fingerprint::path(source).is_ok()
        {
            let capture = self.reopen_native(cursor).map_err(|e| e.halt_at(source))?;
            self.readers[index].capture = Some(capture);
            self.readers[index].parked = false;
        }
        store
            .for_each_frame(source, |frame, version| {
                if let SpoolFrame::Record(record) = frame {
                    self.owe(deriver, owed, source, &record, version);
                }
            })
            .map_err(halted("boundary replay"))?;
        self.finish_source(store, deriver, owed, source, None)?;
        Ok(())
    }

    fn source_proven(&self, index: usize) -> bool {
        let reader = &self.readers[index];
        self.provider == ShadowProvider::Codex
            && crate::services::tui_prompt_dedupe::codex_verified_channel_requires_proof(
                self.channel,
            )
            && crate::services::tui_prompt_dedupe::codex_verified_o_source_allowed(
                self.channel,
                &reader.source,
            )
    }
}

fn owe_end(
    deriver: &mut UnitDeriver,
    owed: &mut impl Owe,
    (source, key): (&SourceId, &str),
    through: u64,
) {
    if let Some(ended) = deriver.restart_projection().take(source, key, through) {
        let derived = deriver.end_projection(&ended);
        if !derived.is_empty() {
            owed.owe(source, &ended.record, derived);
        }
    }
}

#[cfg(unix)]
pub fn replay_ended_body(
    event: &BindingEvent,
    history: &[BindingEvent],
    cursor: &Cursor,
    (start, snapshot): (u64, &Fingerprint),
    version: u32,
    ends: Vec<super::super::restart_end::VerifiedEnd>,
    deadline: Instant,
) -> Option<Vec<super::super::pieces::PieceWork>> {
    use super::super::binding::BindingLog;
    use std::collections::{BTreeMap, BTreeSet, VecDeque};

    let source = &cursor.source;
    let (len, stored) = (snapshot.len, cursor.captured_through);
    if start.max(stored) > len {
        return None;
    }
    let cuts: BTreeMap<_, _> = ends
        .iter()
        .map(|end| (end.cutoff, end.end_id.clone()))
        .collect();
    let mut boundaries = BTreeSet::from([start, stored, len]);
    boundaries.extend(cuts.keys().copied());
    let mut capture = SourceCapture::open(source.clone(), 0).ok()?;
    let mut deriver = UnitDeriver::new(event.channel_id, event.provider);
    deriver
        .restart_projection()
        .install_verified(ends, source)?;
    let mut sources = Sources::new(event.channel_id, event.provider, Arc::new(BindingLog));
    let key = source_key(source);
    let scope = (source, key.as_str());
    let context = (version, Some(history));
    let mut owed = VecDeque::new();
    let mut body = Vec::new();
    for boundary in boundaries {
        if boundary > len || Instant::now() >= deadline {
            return None;
        }
        while capture.read_through() < boundary {
            let before = capture.read_through();
            let CaptureOutcome::Batch(batch) =
                capture.poll((boundary - before).min(MAX_READ_BYTES))
            else {
                return None;
            };
            if capture.read_through() <= before || Instant::now() >= deadline {
                return None;
            }
            for record in &batch.records {
                sources.owe_frame(&mut deriver, &mut owed, scope, record, context);
            }
            drain_body(&mut owed, &mut body, boundary > start)?;
        }
        if capture.captured_through() != boundary {
            let verified = deriver
                .restart_projection()
                .tail(source, capture.captured_through());
            let tail = capture.take_tail(snapshot).ok()?;
            let origin = match verified {
                Some((record, origin)) if tail == *record => Some(origin),
                None if boundary == len && !cuts.contains_key(&boundary) => None,
                _ => return None,
            };
            sources.owe_tail(&mut deriver, &mut owed, scope, &tail, (context, origin));
        }
        if boundary == stored && capture.prefix_hash() != cursor.prefix_hash {
            return None;
        }
        if let Some(id) = cuts.get(&boundary) {
            owe_end(&mut deriver, &mut owed, scope, boundary);
            if !deriver.restart_projection().applied.contains(id) {
                return None;
            }
        }
        drain_body(&mut owed, &mut body, boundary > start)?;
    }
    (Instant::now() < deadline
        && capture.fingerprint().as_ref().ok() == Some(snapshot)
        && Fingerprint::path(source).as_ref().ok() == Some(snapshot))
    .then_some(body)
}

#[cfg(unix)]
fn drain_body(
    work: &mut std::collections::VecDeque<Derived>,
    body: &mut Vec<super::super::pieces::PieceWork>,
    after_start: bool,
) -> Option<()> {
    for item in work.drain(..) {
        match item {
            Derived::Blocked { .. } => return None,
            Derived::Piece(piece) if after_start && piece.unit_key.kind == UnitKind::Body => {
                body.push(piece);
            }
            _ => {}
        }
    }
    Some(())
}
