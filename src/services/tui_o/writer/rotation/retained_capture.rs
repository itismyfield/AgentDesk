use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, IDENTITY_VERSION};

fn parent_ready(deriver: &mut UnitDeriver, link: Option<&SourceLink>) -> bool {
    link.and_then(|link| link.parent.as_ref())
        .is_none_or(|parent| deriver.restart_projection().ready(parent, None))
}

impl<B: BindingEvents> Sources<B> {
    pub(super) fn retired_fork_certified(&self, store: &ChannelStore, link: &SourceLink) -> bool {
        link.parent.is_some()
            && self
                .boundary_scope(&link.source, self.replay_projection)
                .and_then(|scope| store.settled_retired_capture(&link.source, scope))
                .is_some()
    }

    pub(super) fn needs_file(&self, store: &ChannelStore, parent: &SourceId) -> bool {
        #[cfg(unix)]
        if self.owes_ticketless(parent) {
            return true;
        }
        self.native.is_some()
            && store.has_partial_spool(parent)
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

    pub(super) async fn read_lineage(
        &mut self,
        store: &mut ChannelStore,
        parent: &SourceId,
        (through, hash, cuts): (u64, String, Vec<u64>),
        spooled: bool,
    ) -> Result<std::task::Poll<bool>, WriterAlarm> {
        use std::task::Poll;
        let key = source_key(parent);
        if spooled && store.has_partial_spool(parent) {
            self.lineage.remove(&key);
            return Ok(Poll::Ready(false));
        }
        if spooled
            && self
                .lineage
                .get(&key)
                .is_some_and(|held| held.matches_spool(through, &hash, &cuts))
        {
            return Ok(Poll::Ready(true));
        }
        let cached = self.lineage.remove(&key);
        let provider = self.provider;
        let restart = crate::services::tui_o::store::restart_end::subscribe(self.channel);
        let notice = &self.notice;
        let stamp = || {
            (
                *notice.borrow(),
                *restart.borrow(),
                if spooled {
                    None
                } else {
                    Fingerprint::path(parent).ok()
                },
            )
        };
        let before = stamp();
        let lineage = if let Some(file) = &before.2
            && cached
                .as_ref()
                .is_some_and(|held| held.matches_file(file, through, &hash, &cuts))
        {
            cached
        } else if spooled {
            store
                .read_spool(parent, move |spool| {
                    let mut read = Ok(());
                    let lineage =
                        fork_lineage::verified_spool(provider, through, &hash, &cuts, |observe| {
                            let mut skipped = false;
                            read = spool.for_each_frame(|frame, _| match frame {
                                SpoolFrame::Record(record) => observe(record),
                                SpoolFrame::Skipped { start, .. } => skipped |= start < through,
                            });
                            read.is_ok() && !skipped
                        });
                    read.map(|()| lineage)
                })
                .await
                .ok()
                .flatten()
        } else if before.2.is_none() {
            None
        } else {
            let source = parent.clone();
            tokio::task::spawn_blocking(move || {
                fork_lineage::sync(cached, provider, &source, through, &hash, &cuts)
            })
            .await
            .map_err(|error| halt(format!("parent scan: {error}")))?
        };
        #[cfg(all(any(test, feature = "test-support"), unix))]
        super::claude_boundary::boundary_pause("lineage");
        if before != stamp() {
            return Ok(Poll::Pending);
        }
        let Some(lineage) = lineage else {
            return Ok(Poll::Ready(false));
        };
        self.lineage.insert(key, lineage);
        Ok(Poll::Ready(true))
    }

    pub(super) async fn capture_one<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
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
            None => match capture.poll_checked(MAX_READ_BYTES).await {
                CaptureOutcome::Batch(batch) => batch,
                CaptureOutcome::Anomaly(anomaly) => {
                    let (kind, detail) = (anomaly.kind, anomaly.detail);
                    if kind == SourceAnomalyKind::Missing {
                        return if !deriver.has_unsealed() && self.retire_archived(writer, index)? {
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
        if !self.sync_parent(store, &key, deriver, None).await? {
            self.readers[index].pending = Some(batch);
            return Ok(());
        }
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
        if retried && self.readers.iter().all(|reader| reader.pending.is_none()) {
            writer.clear_alarm("spool_full");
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
        let Some(through) =
            self.finish_source(writer.store(), deriver, owed, &batch.source, None)?
        else {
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

    pub(in crate::services::tui_o::writer) fn owe_frame(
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

    pub(super) async fn sync_parent(
        &mut self,
        store: &mut ChannelStore,
        key: &str,
        deriver: &mut UnitDeriver,
        boot: Option<&HashMap<String, (u64, String)>>,
    ) -> Result<bool, WriterAlarm> {
        let Some(parent) = self.lineage_parent(key).cloned() else {
            return Ok(true);
        };
        let link = &self.rotation.links[key];
        let projection = deriver.restart_projection();
        if !projection.needs_source_history(&link.source)
            && self.retired_fork_certified(store, link)
        {
            return Ok(true);
        }
        let parent_key = source_key(&parent);
        let cursor = store.cursor(&parent);
        let through = match boot {
            Some(consumed) => consumed.get(&parent_key).cloned(),
            None => cursor.map(|c| (c.captured_through, c.prefix_hash.clone())),
        };
        let retired = cursor.is_some_and(|c| c.retired);
        let live_parent =
            retired && boot.is_none() && self.native.is_some() && store.has_partial_spool(&parent);
        let synced = if let Some((t, hash)) =
            through.and_then(|(t, hash)| projection.parent_prefix(&parent, t, hash))
        {
            let cuts = projection.cuts(&parent, t);
            let read = self
                .read_lineage(store, &parent, (t, hash, cuts), retired && !live_parent)
                .await?;
            let std::task::Poll::Ready(lineage) = read else {
                return Ok(false);
            };
            lineage
        } else {
            self.lineage.remove(&parent_key);
            false
        };
        if !synced && live_parent && renumbered::source_missing(&parent) {
            return Err(renumbered::halt_if_missing(
                &parent,
                "fork replay requires the missing parent prefix",
            ));
        }
        Ok(true)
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

    pub(super) async fn replay_boundary<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: &SourceId,
    ) -> Result<(), WriterAlarm> {
        let store = writer.store();
        let key = source_key(source);
        if !self.sync_parent(store, &key, deriver, None).await? {
            self.refined.push(source.clone());
            return Ok(());
        }
        if self.native.is_some()
            && store.cursor(source).is_some_and(|c| c.retired)
            && self.lineage_parent(&key).is_some()
        {
            return self.replay_retired_fork(store, deriver, owed, (source, &key));
        }
        if self.defer_replay(store, deriver, source) {
            return Ok(());
        }
        let reader_index = self
            .readers
            .iter()
            .position(|reader| reader.capture.is_none() && &reader.source == source);
        if let Some(index) = reader_index
            && let Some(cursor) = store.cursor(source)
            && !cursor.retired
            && Fingerprint::path(source).is_ok()
        {
            let capture = self
                .reopen_native(cursor)
                .await
                .map_err(|e| e.halt_at(source))?;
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
}

pub(in crate::services::tui_o::writer) fn owe_end(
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
