use super::*;
use crate::services::tui_o::writer::boot::{ResumeReplay, add_elapsed};

#[path = "missing_park.rs"]
mod missing_park;

const PARK_LOG_TARGET: &str = module_path!();

impl ResumeReplay {
    fn replay_branch(&mut self, reason: &'static str, records: u64) {
        let entry = self.costs.replay_branches.entry(reason).or_default();
        entry.0 += 1;
        entry.1 += records;
    }

    fn backfill_branch(&mut self, reason: &'static str, sources: usize) {
        *self.costs.backfill_branches.entry(reason).or_default() += sources;
    }
}

impl<B: BindingEvents> Sources<B> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn resume<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
    ) -> Result<(), WriterAlarm> {
        run_for_test(self.resume_with_clock(
            writer,
            deriver,
            owed,
            SystemTime::now(),
            &SystemTime::now,
        ))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resume_at<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        wall_now: SystemTime,
    ) -> Result<(), WriterAlarm> {
        run_for_test(self.resume_with_clock(writer, deriver, owed, wall_now, &|| wall_now))
    }

    pub(crate) async fn resume_with_clock<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        wall_now: SystemTime,
        check_clock: &(dyn Fn() -> SystemTime + Sync),
    ) -> Result<(), WriterAlarm> {
        let mut replay = ResumeReplay::new();
        let result = self
            .resume_readers(writer, deriver, owed, wall_now, check_clock, &mut replay)
            .await;
        writer
            .boot
            .resume_replay(replay, result.is_ok().then_some(self.replayed));
        result
    }

    pub(super) fn replay_retired_fork(
        &mut self,
        store: &mut ChannelStore,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: (&SourceId, &str),
    ) -> Result<(), WriterAlarm> {
        let mut replay = ResumeReplay::new();
        self.replay_cursor(store, deriver, owed, source, &mut replay, None)?;
        owed.finish_replay(store.ledger());
        let before = replay.backfill.len();
        replay
            .backfill
            .retain(|candidate| candidate.holes.is_empty());
        if before != replay.backfill.len() {
            replay.backfill_branch("fork_with_holes", before - replay.backfill.len());
        }
        self.backfill_replayed(store, deriver, &mut replay)
    }

    async fn resume_readers<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        wall_now: SystemTime,
        check_clock: &(dyn Fn() -> SystemTime + Sync),
        replay: &mut ResumeReplay,
    ) -> Result<(), WriterAlarm> {
        self.replay_projection = deriver.replay_projection();
        deriver.restore_started_bodies(writer.store().ledger());
        if self.reader_config.is_some() {
            self.observe_clock(wall_now)?;
            writer
                .store()
                .prepare_cleanup_witnesses()
                .map_err(halted("witness directory"))?;
        }
        self.check_scoped_metadata(writer.store())?;
        self.refined.clear();
        renumbered::unique(writer.store().cursors()).map_err(halt)?;
        let (mut rotation, checkpoint, atomic) = writer
            .store()
            .binding_snapshot()
            .map_err(halted("rotation"))?;
        if checkpoint.is_some() {
            let suspension = self.suspension.clone();
            let applied = writer
                .store()
                .apply_resolved_boundaries_filtered(|source| !suspension.contains(source))
                .map_err(halted("resolved boundary"))?;
            if !applied.is_empty() {
                rotation = writer.store().rotation().map_err(halted("rotation"))?;
            }
        }
        self.rotation = rotation;
        self.checkpoint = checkpoint;
        let logged = self.read_log(writer, 0)?;
        if atomic {
            self.restore_reader_projection(logged.as_ref());
        }
        self.current = Current::of(logged.as_ref(), self.checkpoint);
        self.view_tail = logged
            .as_ref()
            .and_then(|l| l.0.last())
            .map_or(0, |e| e.seq);
        let replay_rotation = match (checkpoint, &logged) {
            (Some(seq), log) if !atomic => {
                let upgraded = match log {
                    Some((_, events))
                        if seq == 0 || events.binary_search_by_key(&seq, |e| e.seq).is_ok() =>
                    {
                        self.seed_hops(writer, events, seq)?
                    }
                    _ => None,
                };
                upgraded.ok_or_else(|| {
                    self.log_unavailable("checkpoint upgrade needs the complete binding log")
                })?;
                None
            }
            (None, Some(logged)) => self
                .names
                .start(writer.store(), logged)?
                .map(|seq| self.seed_rotation(writer.store(), &logged.1, seq, false))
                .transpose()?,
            _ => None,
        };
        let mut cursors: Vec<_> = writer
            .store()
            .cursors()
            .filter(|cursor| self.resume_selected(&cursor.source))
            .cloned()
            .collect();
        let _order_work = replay_order::sort(
            replay_rotation.as_ref().unwrap_or(&self.rotation),
            &mut cursors,
        );
        let now = Instant::now();
        let consumed: HashMap<String, (u64, String)> = (cursors.iter())
            .map(|cursor| {
                (
                    source_key(&cursor.source),
                    (cursor.captured_through, cursor.prefix_hash.clone()),
                )
            })
            .collect();
        if checkpoint.is_some() {
            self.reevaluate_boundaries(writer, deriver, owed, false, |_| true)
                .await?;
        }
        let bindings = logged.as_ref().map(|(raw, _)| raw.as_slice());
        for cursor in cursors {
            let key = self.owe_key(&cursor.source);
            let source = (&cursor.source, key.as_str());
            if !self
                .sync_parent(writer.store(), &key, deriver, Some(&consumed))
                .await?
            {
                self.refined.push(cursor.source.clone());
            }
            let missing_now = || renumbered::source_missing(&cursor.source);
            let reopened = (!cursor.retired).then(|| {
                replay.costs.source_opens += 1;
                let reopened = add_elapsed(&mut replay.costs.source_open_verify, || {
                    self.reopen_native(&cursor)
                });
                if reopened.is_ok() {
                    replay.costs.source_prefix_bytes += cursor.captured_through;
                }
                reopened
            });
            let capture = match reopened.transpose() {
                Ok(capture) => capture,
                Err(Reopen::Unread(error))
                    if (self.reader_config.is_some()
                        || self.producer_absent
                        || self.current.historical(&cursor.source)
                        || archive_eof::candidate(self.provider, &cursor.source))
                        && error.kind() == std::io::ErrorKind::NotFound
                        && add_elapsed(&mut replay.costs.source_open_verify, missing_now) =>
                {
                    None
                }
                Err(failed) => return Err(failed.halt_at(&cursor.source)),
            };
            let captured_any = match capture
                .is_none()
                .then(|| self.settled_parked_replay(&cursor, &key))
                .flatten()
            {
                Some(captured) => {
                    replay.replay_branch("parked_proof", 0);
                    replay.backfill_branch("parked_proof", 1);
                    captured
                }
                None => {
                    self.replay_cursor(writer.store(), deriver, owed, source, replay, bindings)?
                }
            };
            if capture.is_some() && self.rotation.missing_parked.remove(&key).is_some() {
                self.dirty = true;
                tracing::info!(channel = self.channel, path = %cursor.source.path.display(), "[tui_o] parked source reopened");
            }
            let mut reader = Reader::new(cursor.source.clone(), capture);
            reader.captured_any = captured_any
                || !writer
                    .store()
                    .ledger()
                    .gc_segments(&cursor.source)
                    .is_empty();
            reader.rotated_at = self.rotation.successors.contains_key(&key).then_some(now);
            if cursor.retired {
                #[cfg(unix)]
                if let Some(native) = &mut self.native {
                    native.defer(&cursor);
                }
                reader.retired_watch = Some(
                    if self.reader_config.is_some() || self.provider == ShadowProvider::Claude {
                        RetiredWatch::Path
                    } else {
                        RetiredWatch::PathUntil(now + RETIRED_WATCH)
                    },
                );
            }
            reader.drain_to = self
                .rotation
                .successors
                .get(&key)
                .and_then(|next| next.drain_to)
                .filter(|end| cursor.captured_through < *end);
            if self.reader_config.is_some() && !cursor.retired {
                let mut ended = reader.capture.as_ref().is_none_or(|capture| {
                    add_elapsed(&mut replay.costs.source_open_verify, || {
                        capture.file_len().ok() == Some(cursor.captured_through)
                    })
                });
                reader.observation = writer
                    .store()
                    .cleanup_witness(&cursor.source)
                    .map_err(halted("cleanup witness"))?;
                reader.persisted_at = reader.observation.as_ref().map(|w| w.observed_at);
                if ended && let Some(capture) = reader.capture.as_ref() {
                    let fp = add_elapsed(&mut replay.costs.source_open_verify, || {
                        capture.reopened_eof(cursor.captured_through, &cursor.prefix_hash)
                    })
                    .map_err(|e| halt(format!("restore EOF: {e}")))?;
                    if let Some(fp) = fp {
                        let checked_at = check_clock();
                        self.observe_clock(checked_at)?;
                        if fp.modified > checked_at {
                            return Err(halt(format!(
                                "source mtime is in the future: source={} modified={:?} sampled_at={wall_now:?} checked_at={checked_at:?} replay_elapsed_ms={}",
                                cursor.source.path.display(),
                                fp.modified,
                                replay.elapsed().as_millis()
                            )));
                        }
                    } else {
                        ended = false;
                    }
                }
                if ended {
                    self.pend_at_end(&key, cursor.captured_through);
                }
            }
            self.readers.push(reader);
        }
        if let Some(native) = &self.native {
            native.measure();
        }
        replay.begin_postprocess();
        self.flush(writer)?;
        for index in 0..self.readers.len() {
            let reader = &self.readers[index];
            if missing_reader(reader)
                && !self.current.historical(&reader.source)
                && archive_eof::candidate(self.provider, &reader.source)
            {
                self.retire_boot_archive(
                    writer,
                    index,
                    deriver.has_unsealed(),
                    check_clock,
                    &mut replay.costs.source_open_verify,
                )?;
            }
        }
        let observed = self.reader_config.is_some();
        for index in 0..self.readers.len() {
            if missing_reader(&self.readers[index]) {
                self.settle_missing(writer, index, wall_now, deriver.has_unsealed())?;
                continue;
            }
            if !observed {
                continue;
            }
            let reader = &mut self.readers[index];
            let cursor = writer
                .store()
                .cursor(&reader.source)
                .cloned()
                .ok_or_else(|| halt("restore cursor missing"))?;
            if !cursor.retired
                && self.rotation.successors.contains_key(&reader.key)
                && reader.drain_to.is_none()
                && let Some(capture) = reader.capture.as_ref().filter(|capture| {
                    add_elapsed(&mut replay.costs.source_open_verify, || {
                        capture.file_len().ok() == Some(cursor.captured_through)
                    })
                })
            {
                let Some(fingerprint) = add_elapsed(&mut replay.costs.source_open_verify, || {
                    capture.reopened_eof(cursor.captured_through, &cursor.prefix_hash)
                })
                .map_err(|e| halt(format!("restore validation: {e}")))?
                else {
                    continue;
                };
                let witness = witness(&cursor, fingerprint, wall_now);
                writer
                    .store()
                    .write_cleanup_witness(&witness)
                    .map_err(halted("restore witness"))?;
                reader.persisted_at = Some(wall_now);
                reader.observation = Some(witness);
                if self.reader_config.is_some_and(|c| c.dormant) {
                    reader.capture = None;
                    reader.dormant = Some(now + DORMANT_POLL);
                }
            }
        }
        self.flush(writer)?;
        self.clear_due = true;
        if checkpoint.is_some() {
            self.settle_cleared(writer)?;
            self.wake_resumed_proofs(writer)?;
        }
        self.reconcile_boundary_pending(writer, deriver, owed, true)
            .await?;
        self.replayed = owed.finish_replay(writer.store().ledger());
        self.backfill_replayed(writer.store(), deriver, replay)?;
        #[cfg(any(test, feature = "test-support"))]
        {
            self.replayed.order_links_checked = _order_work.links_checked;
        }
        Ok(())
    }

    pub fn tend<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        self.tend_at(writer, SystemTime::now())
    }

    pub fn tend_at<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        wall_now: SystemTime,
    ) -> Result<(), WriterAlarm> {
        let observed = self.reader_config.is_some();
        let verified = if observed {
            self.observe_clock(wall_now)?;
            self.validation_result(writer, wall_now)?
        } else {
            None
        };
        let now = Instant::now();
        let captured: HashSet<_> = self
            .readers
            .iter()
            .filter(|r| r.captured_any)
            .map(|r| r.key.clone())
            .collect();
        for index in 0..self.readers.len() {
            let reader = &self.readers[index];
            if reader.parked {
                continue;
            }
            if let Some(watch) = reader.retired_watch {
                if self.readers[index].watch_growth(watch, writer.store(), now) {
                    let source = self.readers[index].source.clone();
                    if self.unretire(writer, &source)? {
                        transition::regrowth_alarm(writer, source);
                    }
                }
                continue;
            }
            if reader.capture.is_none() && (reader.pending.is_some() || reader.drain_to.is_some()) {
                return Err(halt("closed reader retains a capture obligation"));
            }
            let Some(next) = self.rotation.successors.get(&reader.key) else {
                continue;
            };
            if reader.dormant.is_some_and(|deadline| now < deadline) && verified != Some(index) {
                continue;
            }
            let fp = if observed {
                match Fingerprint::path(&reader.source) {
                    Ok(fp) => fp,
                    Err((SourceAnomalyKind::Missing, _)) => {
                        self.settle_missing(writer, index, wall_now, true)?;
                        continue;
                    }
                    Err((kind, detail)) => return Err(halt(format!("source {kind:?}: {detail}"))),
                }
            } else {
                let Some(fp) = reader
                    .capture
                    .as_ref()
                    .and_then(|capture| capture.fingerprint().ok())
                else {
                    continue;
                };
                fp
            };
            let cursor = writer
                .store()
                .cursor(&reader.source)
                .cloned()
                .ok_or_else(|| halt("reader cursor missing"))?;
            if observed && fp.modified > wall_now {
                return Err(halt("source mtime is in the future"));
            }
            if fp.len < cursor.captured_through {
                return Err(halt("source shrank below durable cursor"));
            }
            let grew = fp.len > cursor.captured_through;
            let late_growth =
                grew || (!observed && reader.quiet.is_some_and(|(len, _)| fp.len != len));
            let successor_captured = captured.contains(&source_key(&next.source));
            let proven = next.proof.is_some();
            let aged = !proven
                && self.aged_replacement_due(reader, now, wall_now)
                && reader.idle.as_ref().is_some_and(|(held, _)| *held == fp);
            if grew {
                self.wake(writer, index)?;
            }
            let reader = &mut self.readers[index];
            if late_growth
                && !reader.growth_alarmed
                && reader
                    .rotated_at
                    .is_some_and(|at| now - at > OLD_GROWTH_ALARM)
            {
                reader.growth_alarmed = true;
                writer.alarm(WriterAlarm::SourceStillGrowing {
                    source: reader.source.clone(),
                });
            }
            if grew || !drained(reader, &cursor) {
                reader.idle = None;
                reader.quiet = (!observed).then_some((fp.len, now));
                if grew {
                    reader.observation = None;
                }
                continue;
            }
            let same = reader.idle.as_ref().filter(|(old, _)| *old == fp);
            let idle_since = same.map_or(now, |(_, since)| *since);
            let quiet_since = reader
                .quiet
                .filter(|(len, _)| {
                    *len == fp.len && successor_captured && (!observed || same.is_some())
                })
                .map_or(now, |(_, since)| since);
            reader.idle = Some((fp.clone(), idle_since));
            reader.quiet = Some((fp.len, quiet_since));
            let retire = (proven || aged)
                && successor_captured
                && now - quiet_since >= RETIRE_QUIET
                && !self.needs_file(writer.store(), &cursor.source);
            let reader = &mut self.readers[index];
            let (offset, mut watch) = (cursor.captured_through, None);
            if observed {
                let unchanged = reader.observation.as_mut().is_some_and(|observation| {
                    let matches = observation.bound_to(&cursor)
                        && observation.fingerprint == fp
                        && wall_now >= observation.observed_at;
                    if matches {
                        observation.observed_at = wall_now;
                    }
                    matches
                });
                if !unchanged {
                    reader.observation = None;
                }
                let sleep = self.reader_config.is_some_and(|c| c.dormant)
                    && reader.dormant.is_none()
                    && now - idle_since >= DORMANT_QUIET;
                let refresh = reader.persisted_at.is_none_or(|at| {
                    wall_now
                        .duration_since(at)
                        .is_ok_and(|gap| gap >= WITNESS_REFRESH)
                });
                if verified == Some(index) {
                    if retire {
                        watch = Some(RetiredWatch::Path);
                    } else if sleep {
                        reader.capture = None;
                        reader.dormant = Some(now + DORMANT_POLL);
                    }
                } else if (retire || sleep || refresh || !unchanged) && self.validation.is_none() {
                    self.start_validation(cursor, fp, wall_now);
                }
            } else if retire {
                if aged {
                    let checked = reader
                        .capture
                        .as_ref()
                        .ok_or_else(|| halt("aged reader is not open"))?
                        .verify_eof(offset, &cursor.prefix_hash)
                        .map_err(|e| halt(format!("aged EOF validation: {e}")))?;
                    if checked != fp
                        || Fingerprint::path(&reader.source).ok().as_ref() != Some(&checked)
                    {
                        reader.idle = None;
                        continue;
                    }
                }
                let until = now + RETIRED_WATCH;
                watch = Some(match Fingerprint::path(&reader.source) {
                    Ok(path) if (path.dev, path.ino) == (fp.dev, fp.ino) => {
                        RetiredWatch::PathUntil(until)
                    }
                    _ => RetiredWatch::Descriptor(until),
                });
            }
            let reader = &mut self.readers[index];
            if let Some(watch) = watch {
                writer
                    .store()
                    .set_retired(&reader.source, true)
                    .map_err(halted("retire"))?;
                if !proven {
                    tracing::info!(channel = self.channel, source = %reader.source.path.display(),
                        offset, "[tui_o] cleanup retired drained source after long silence");
                }
                reader.retire(watch);
            }
            if let Some(deadline) = &mut reader.dormant {
                *deadline = now + DORMANT_POLL;
            }
        }
        self.publish_reader_count(writer);
        Ok(())
    }

    pub(super) fn wake<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
    ) -> Result<(), WriterAlarm> {
        let reader = &mut self.readers[index];
        if reader.dormant.is_some() {
            let cursor = writer
                .store()
                .cursor(&reader.source)
                .ok_or_else(|| halt("dormant cursor missing"))?;
            reader.capture = Some(
                owe::reopen_native(&mut self.native, self.channel, self.provider, cursor)
                    .map_err(|failed| failed.halt_at(&reader.source))?,
            );
            reader.dormant = None;
            reader.idle = None;
        }
        Ok(())
    }

    fn observe_clock(&mut self, now: SystemTime) -> Result<(), WriterAlarm> {
        if self.last_wall.replace(now).is_some_and(|last| now < last) {
            for reader in &mut self.readers {
                reader.observation = None;
                reader.idle = None;
                reader.quiet = None;
            }
            self.validation = None;
            return Err(halt("wall clock regressed; cleanup evidence invalidated"));
        }
        Ok(())
    }

    fn retire_boot_archive<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        unsealed: bool,
        check_clock: &(dyn Fn() -> SystemTime + Sync),
        source_open_verify: &mut Duration,
    ) -> Result<(), WriterAlarm> {
        let reader = &self.readers[index];
        let source = reader.source.clone();
        let failure = |detail: String| renumbered::halt_if_missing(&source, detail);
        let cursor = writer
            .store()
            .cursor(&source)
            .cloned()
            .ok_or_else(|| halt("archive boot cursor missing"))?;
        if unsealed || !drained(reader, &cursor) || reader.capture.is_some() {
            return Err(failure("archive boot retains a capture obligation".into()));
        }
        let checked_at = check_clock();
        self.observe_clock(checked_at)?;
        let proof = add_elapsed(source_open_verify, || {
            archive_eof::verify(self.provider, &cursor, checked_at)
        })
        .map_err(|error| failure(format!("archive boot verification: {error}")))?;
        let current = writer
            .store()
            .cursor(&source)
            .cloned()
            .ok_or_else(|| halt("archive boot cursor disappeared"))?;
        if !drained(&self.readers[index], &current) {
            return Err(failure("archive boot reader obligations changed".into()));
        }
        let checked_at = check_clock();
        self.observe_clock(checked_at)?;
        add_elapsed(source_open_verify, || proof.recheck(&current, checked_at))
            .map_err(|error| failure(format!("archive boot commit: {error}")))?;
        writer
            .store()
            .set_retired(&source, true)
            .map_err(halted("archive boot retire"))?;
        let watch = if self.reader_config.is_some() {
            RetiredWatch::Path
        } else {
            RetiredWatch::Expired
        };
        self.readers[index].retire(watch);
        tracing::info!(channel = self.channel, path = %source.path.display(),
            offset = cursor.captured_through, "[tui_o] retired archive at verified boot EOF");
        Ok(())
    }

    fn archived_source(&self, source: &SourceId) -> bool {
        self.provider == ShadowProvider::Codex
            && crate::services::codex_tui::rollout_index::archived_rollout(&source.path)
    }

    fn claude_caught_up(&self) -> bool {
        self.provider == ShadowProvider::Claude
            && matches!(self.current, Current::Known(_))
            && self.retention_caught_up()
    }

    pub(super) fn settle_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        now: SystemTime,
        unsealed: bool,
    ) -> Result<(), WriterAlarm> {
        let failure = if self.reader_config.is_some() {
            self.cleanup_missing(writer, index, now).err()
        } else {
            Some(WriterAlarm::HaltedMissingSource {
                source: self.readers[index].source.clone(),
                detail: "missing source still has a capture obligation".into(),
            })
        };
        if let Some(alarm) = failure {
            let can_fallback = matches!(alarm, WriterAlarm::HaltedMissingSource { .. })
                && writer.store().io_failure().is_none();
            if !can_fallback
                || !(self.retire_missing(writer, index, unsealed)?
                    || self.park_missing(writer, index, unsealed))
            {
                return Err(alarm);
            }
        }
        Ok(())
    }

    fn retire_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        unsealed: bool,
    ) -> Result<bool, WriterAlarm> {
        let reader = &self.readers[index];
        let store = writer.store();
        let Some(cursor) = store.cursor(&reader.source).cloned() else {
            return Ok(false);
        };
        let settled = if self.provider == ShadowProvider::Claude {
            self.claude_caught_up()
                && self.current.historical(&reader.source)
                && store.ledger().unresolved().is_none()
                && !self.needs_file(store, &reader.source)
        } else {
            !unsealed && self.archived_source(&reader.source)
        };
        let Some(capture) = &reader.capture else {
            return Ok(false);
        };
        if !settled || !drained(reader, &cursor) || !renumbered::source_missing(&reader.source) {
            return Ok(false);
        }
        let Ok(fp) = capture.verify_eof(cursor.captured_through, &cursor.prefix_hash) else {
            return Ok(false);
        };
        if fp.modified > SystemTime::now() {
            return Ok(false);
        }
        writer
            .store()
            .set_retired(&reader.source, true)
            .map_err(halted("missing retire"))?;
        tracing::info!(channel = self.channel, source = %reader.source.path.display(),
            offset = cursor.captured_through, modified = ?fp.modified,
            "[tui_o] retired missing source at verified EOF");
        let watch = if self.reader_config.is_some() || self.provider == ShadowProvider::Claude {
            RetiredWatch::Path
        } else {
            RetiredWatch::Expired
        };
        self.readers[index].retire(watch);
        Ok(true)
    }

    fn cleanup_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
        now: SystemTime,
    ) -> Result<(), WriterAlarm> {
        let reader = &mut self.readers[index];
        let cursor = writer
            .store()
            .cursor(&reader.source)
            .ok_or_else(|| halt("cleanup cursor missing"))?;
        let missing = |detail: &str| renumbered::halt_if_missing(&reader.source, detail);
        let next = self.rotation.successors.get(&reader.key);
        let observation = reader
            .observation
            .as_ref()
            .filter(|w| w.bound_to(cursor) && w.eligible(now));
        if !next.is_some_and(|next| next.proof.is_none())
            || !drained(reader, cursor)
            || !renumbered::source_missing(&reader.source)
        {
            return Err(missing(
                "missing source has no fresh drained cleanup evidence",
            ));
        }
        let observation = observation
            .ok_or_else(|| missing("missing source has no fresh cleanup observation"))?;
        if let Some(capture) = &reader.capture {
            let fp = capture
                .verify_eof(cursor.captured_through, &cursor.prefix_hash)
                .map_err(|e| halt(format!("missing open FD: {e}")))?;
            if fp.modified != observation.fingerprint.modified {
                return Err(halt("missing open FD was modified after observation"));
            }
        }
        let alarm = WriterAlarm::CleanupRetired {
            source: reader.source.clone(),
            offset: cursor.captured_through,
            modified: observation.fingerprint.modified,
            age: now
                .duration_since(observation.fingerprint.modified)
                .map_err(|_| halt("cleanup mtime is in the future"))?,
        };
        writer
            .store()
            .set_retired(&reader.source, true)
            .map_err(halted("cleanup retire"))?;
        tracing::warn!(source = %reader.source.path.display(), ?alarm, anomaly = "Missing", "[tui_o] cleanup retired drained source");
        writer.alarm(alarm);
        reader.retire(RetiredWatch::Path);
        Ok(())
    }

    fn start_validation(
        &mut self,
        cursor: Cursor,
        fingerprint: Fingerprint,
        observed_at: SystemTime,
    ) {
        let (send, result) = mpsc::channel();
        let snapshot = cursor.clone();
        #[cfg(any(test, feature = "test-support"))]
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(any(test, feature = "test-support"))]
        let done = ready.clone();
        tokio::task::spawn_blocking(move || {
            let verify = || {
                let capture = SourceCapture::reopen(
                    snapshot.source,
                    snapshot.captured_through,
                    &snapshot.prefix_hash,
                )?;
                capture.verify_eof(snapshot.captured_through, &snapshot.prefix_hash)
            };
            let _ = send.send(verify());
            #[cfg(any(test, feature = "test-support"))]
            done.store(true, std::sync::atomic::Ordering::Release);
        });
        #[cfg(any(test, feature = "test-support"))]
        {
            self.jobs_started += 1;
        }
        self.validation = Some(Validation {
            cursor,
            fingerprint,
            observed_at,
            result,
            #[cfg(any(test, feature = "test-support"))]
            ready,
        });
    }

    pub(super) fn validation_result<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        now: SystemTime,
    ) -> Result<Option<usize>, WriterAlarm> {
        #[cfg(test)]
        if self.hold_validation {
            return Ok(None);
        }
        let Some(job) = &self.validation else {
            return Ok(None);
        };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(halt("prefix validation worker disappeared"));
            }
        };
        let Some(job) = self.validation.take() else {
            return Err(halt("prefix validation job disappeared"));
        };
        let Some(index) = self
            .readers
            .iter()
            .position(|r| r.source == job.cursor.source)
        else {
            return Ok(None);
        };
        let cursor = writer
            .store()
            .cursor(&job.cursor.source)
            .ok_or_else(|| halt("verification cursor missing"))?;
        if cursor != &job.cursor || !drained(&self.readers[index], cursor) || now < job.observed_at
        {
            return Ok(None);
        }
        let current = match Fingerprint::path(&job.cursor.source) {
            Ok(fp) => fp,
            Err((SourceAnomalyKind::Missing, _)) => return Ok(None),
            Err((kind, detail)) => return Err(halt(format!("source {kind:?}: {detail}"))),
        };
        if current != job.fingerprint {
            return Ok(None);
        }
        let fp = result.map_err(|e| halt(format!("prefix validation: {e}")))?;
        if fp != job.fingerprint {
            return Ok(None);
        }
        let observation = witness(cursor, fp, job.observed_at);
        writer
            .store()
            .write_cleanup_witness(&observation)
            .map_err(halted("cleanup witness refresh"))?;
        let reader = &mut self.readers[index];
        reader.persisted_at = Some(job.observed_at);
        if reader.observation.as_ref().is_none_or(|old| {
            old.fingerprint != observation.fingerprint || !old.bound_to(&job.cursor)
        }) {
            reader.observation = Some(observation);
        }
        Ok(Some(index))
    }
}

fn witness(cursor: &Cursor, fingerprint: Fingerprint, observed_at: SystemTime) -> CleanupWitness {
    CleanupWitness {
        source: cursor.source.clone(),
        captured_through: cursor.captured_through,
        prefix_hash: cursor.prefix_hash.clone(),
        fingerprint,
        observed_at,
    }
}

fn drained(reader: &Reader, cursor: &Cursor) -> bool {
    !cursor.retired
        && reader.quiescent()
        && reader
            .capture
            .as_ref()
            .is_none_or(|c| c.captured_through() == cursor.captured_through)
}

fn missing_reader(reader: &Reader) -> bool {
    reader.capture.is_none() && reader.retired_watch.is_none() && reader.dormant.is_none()
}
