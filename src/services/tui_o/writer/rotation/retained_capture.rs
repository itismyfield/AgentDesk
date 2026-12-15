//! Verified rotated sources drain their retained descriptor under historical ownership.

use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION};

fn parent_ready(deriver: &mut UnitDeriver, link: Option<&SourceLink>) -> bool {
    link.and_then(|link| link.parent.as_ref())
        .is_none_or(|parent| deriver.restart_projection().ready(parent, None))
}

impl<B: BindingEvents> Sources<B> {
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
        self.sync_parent(&key, deriver.restart_projection(), |parent| {
            store
                .cursor(parent)
                .map(|c| (c.captured_through, c.prefix_hash.clone()))
        });
        let reader = &mut self.readers[index];
        if !deriver
            .restart_projection()
            .ready(&batch.source, reader.capture.as_ref())
            || !parent_ready(deriver, self.rotation.links.get(&key))
        {
            if !batch.records.is_empty() {
                reader.pending = Some(batch);
            }
            return Ok(());
        }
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

    fn owe_tail(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: (&SourceId, &str),
        tail: &CapturedRecord,
        (context, origin): (
            (u32, Option<&[BindingEvent]>),
            Option<super::super::input_notices::NoticeOrigin>,
        ),
    ) {
        let projection = deriver.restart_projection();
        if projection.consumed(source.1, tail.end) {
            return;
        }
        if serde_json::from_slice::<serde_json::Value>(&tail.line)
            .is_err_and(|error| error.is_eof())
        {
            projection.advance_bytes(source.1, tail);
        } else {
            self.owe_with_binding_log(deriver, owed, source, tail, context, origin);
        }
    }

    pub(super) fn defer_replay(&mut self, deriver: &mut UnitDeriver, source: &SourceId) -> bool {
        let wait = self.refined.iter().any(|parent| {
            parent == source
                || self
                    .rotation
                    .successors
                    .get(&source_key(parent))
                    .is_some_and(|next| &next.source == source)
        }) || !deriver.restart_projection().ready(source, None)
            || !parent_ready(deriver, self.rotation.link(source));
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
        if self.defer_replay(deriver, source) {
            return Ok(());
        }
        let store = writer.store();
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
        self.sync_parent(&source_key(source), deriver.restart_projection(), |p| {
            store
                .cursor(p)
                .map(|c| (c.captured_through, c.prefix_hash.clone()))
        });
        if self.defer_replay(deriver, source) {
            return Ok(());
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
