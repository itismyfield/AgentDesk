//! Explicit reader policy, leaving the existing actor on its legacy path.

use super::*;
use crate::services::tui_o::writer::boot::{ResumeReplay, add_elapsed};

#[path = "missing_park.rs"]
mod missing_park;

const PARK_LOG_TARGET: &str = module_path!();

impl<B: BindingEvents> Sources<B> {
    /// Applies operator-resolved boundaries, re-derives every retained spool with predecessors
    /// first, then reopens each source at its cursor.
    pub fn resume<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
    ) -> Result<(), WriterAlarm> {
        self.resume_with_clock(writer, deriver, owed, SystemTime::now(), &SystemTime::now)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resume_at<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        wall_now: SystemTime,
    ) -> Result<(), WriterAlarm> {
        // Explicit-time callers use the same clock for replay and cleanup witnesses.
        self.resume_with_clock(writer, deriver, owed, wall_now, &|| wall_now)
    }

    pub(crate) fn resume_with_clock<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        wall_now: SystemTime,
        check_clock: &dyn Fn() -> SystemTime,
    ) -> Result<(), WriterAlarm> {
        let mut replay = ResumeReplay::new();
        let result = self.resume_readers(writer, deriver, owed, wall_now, check_clock, &mut replay);
        writer
            .boot
            .resume_replay(replay, result.is_ok().then_some(self.replayed));
        result
    }

    fn resume_readers<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        wall_now: SystemTime,
        check_clock: &dyn Fn() -> SystemTime,
        replay: &mut ResumeReplay,
    ) -> Result<(), WriterAlarm> {
        if self.reader_config.is_some() {
            self.observe_clock(wall_now)?;
            writer
                .store()
                .prepare_cleanup_witnesses()
                .map_err(halted("witness directory"))?;
        }
        self.check_scoped_metadata(writer.store())?;
        self.refined.clear();
        #[cfg(unix)]
        self.codex_fresh_tried.clear();
        let suspension = self.suspension.clone();
        let resolved = if suspension.is_empty() {
            writer.store().apply_resolved_boundaries()
        } else {
            writer
                .store()
                .apply_resolved_boundaries_filtered(|source| !suspension.contains(source))
        };
        resolved.map_err(halted("resolved boundary"))?;
        renumbered::unique(writer.store().cursors()).map_err(halt)?;
        self.rotation = writer.store().rotation().map_err(halted("rotation"))?;
        let checkpoint = writer.store().binding_checkpoint();
        self.checkpoint = checkpoint.map_err(halted("binding checkpoint"))?;
        let logged = self.read_log(writer, 0)?;
        self.current = Current::of(logged.as_ref(), self.checkpoint);
        self.view_tail = logged
            .as_ref()
            .and_then(|l| l.0.last())
            .map_or(0, |e| e.seq);
        if let Some(logged) = &logged {
            let checkpoint = self.names.start(
                writer.store(),
                logged,
                self.checkpoint,
                self.native.is_some(),
            )?;
            if let Some(checkpoint) = checkpoint {
                self.restore_hops(writer, &logged.1, checkpoint)?;
            }
        }
        let mut cursors: Vec<_> = writer
            .store()
            .cursors()
            .filter(|cursor| self.resume_selected(&cursor.source))
            .cloned()
            .collect();
        replay.costs.sources = cursors.len();
        let _order_work = replay_order::sort(&self.rotation, &mut cursors);
        let now = Instant::now();
        let consumed: HashMap<String, (u64, String)> = (cursors.iter())
            .map(|cursor| {
                (
                    source_key(&cursor.source),
                    (cursor.captured_through, cursor.prefix_hash.clone()),
                )
            })
            .collect();
        #[cfg(unix)]
        self.settle_codex_fresh(writer, deriver, owed, false, None)?;
        self.reevaluate_boundaries(writer, deriver, owed, false, |_| true)?;
        let bindings = logged.as_ref().map(|(raw, _)| raw.as_slice());
        for cursor in cursors {
            let key = self.owe_key(&cursor.source);
            let source = (&cursor.source, key.as_str());
            self.sync_parent(
                writer.store(),
                &key,
                deriver.restart_projection(),
                |parent| consumed.get(&source_key(parent)).cloned(),
            );
            if let Some(SourceLink {
                boundary: Boundary::Pending { .. },
                ..
            }) = self.rotation.links.get(&key)
            {
                let source = cursor.source.clone();
                self.raised.push(WriterAlarm::BoundaryPending { source });
            }
            let missing_now = || {
                matches!(
                    Fingerprint::path(&cursor.source),
                    Err((SourceAnomalyKind::Missing, _))
                )
            };
            let settled = self
                .settled_parked_replay(&cursor, &key)
                .filter(|_| add_elapsed(&mut replay.costs.source_open_verify, missing_now));
            let mut captured_any = match settled {
                Some(captured_any) => captured_any,
                None => {
                    self.replay_cursor(writer.store(), deriver, owed, source, replay, bindings)?
                }
            };
            let retired_path = cursor.retired && self.native.is_none();
            let reopened = (!retired_path).then(|| {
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
                Err(Reopen::Unread(_)) if cursor.retired => None,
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
            if capture.is_some() {
                if settled.is_some() {
                    captured_any = self.replay_cursor(
                        writer.store(),
                        deriver,
                        owed,
                        source,
                        replay,
                        bindings,
                    )?;
                }
                if self.rotation.missing_parked.remove(&key).is_some() {
                    self.dirty = true;
                    tracing::info!(channel = self.channel, path = %cursor.source.path.display(), "[tui_o] parked source reopened");
                }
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
                reader.retired_watch = Some(if self.reader_config.is_some() {
                    RetiredWatch::Path
                } else if retired_path || reader.capture.is_some() {
                    RetiredWatch::PathUntil(now + RETIRED_WATCH)
                } else {
                    RetiredWatch::Expired
                });
            }
            reader.drain_to = match self.rotation.successors.get(&key) {
                // A record written before the rotation length was kept holds to the length now.
                Some(next) if next.seq.is_none() => reader.backlog_end(),
                Some(next) => next.drain_to.filter(|end| cursor.captured_through < *end),
                None => None,
            };
            let mut ended = if retired_path {
                false
            } else {
                (reader.capture.as_ref()).is_none_or(|capture| {
                    add_elapsed(&mut replay.costs.source_open_verify, || {
                        capture.file_len().ok() == Some(cursor.captured_through)
                    })
                })
            };
            if self.reader_config.is_some() && !cursor.retired {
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
            }
            if (cursor.retired || self.reader_config.is_some()) && ended {
                self.pend_at_end(&key, cursor.captured_through);
            }
            reader.capture = reader.capture.filter(|_| !cursor.retired);
            self.readers.push(reader);
        }
        replay.begin_postprocess();
        self.restore_legacy_hops(writer)?;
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
        if self.reader_config.is_some() {
            for index in 0..self.readers.len() {
                if missing_reader(&self.readers[index]) {
                    if let Err(alarm) = self.cleanup_missing(writer, index, wall_now) {
                        if writer.store().io_failure().is_some()
                            || !self.park_missing(writer, index, deriver.has_unsealed())
                        {
                            return Err(alarm);
                        }
                    }
                    continue;
                }
                let reader = &mut self.readers[index];
                let cursor = writer
                    .store()
                    .cursor(&reader.source)
                    .cloned()
                    .ok_or_else(|| halt("restore cursor missing"))?;
                if !cursor.retired
                    && self
                        .rotation
                        .successors
                        .contains_key(&source_key(&reader.source))
                    && reader.drain_to.is_none()
                    && let Some(capture) = reader.capture.as_ref().filter(|capture| {
                        add_elapsed(&mut replay.costs.source_open_verify, || {
                            capture.file_len().ok() == Some(cursor.captured_through)
                        })
                    })
                {
                    let Some(fingerprint) =
                        add_elapsed(&mut replay.costs.source_open_verify, || {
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
        }
        if self.reader_config.is_none() {
            for index in 0..self.readers.len() {
                if missing_reader(&self.readers[index])
                    && !self.park_missing(writer, index, deriver.has_unsealed())
                {
                    return Err(WriterAlarm::HaltedMissingSource {
                        source: self.readers[index].source.clone(),
                        detail: "source reopen: missing source still has a capture obligation"
                            .into(),
                    });
                }
            }
        }
        self.flush(writer)?;
        // Clear ends published while the actor was down, and proofs boot put to sleep, apply now.
        self.clear_due = true;
        self.settle_cleared(writer)?;
        self.wake_resumed_proofs(writer)?;
        self.reconcile_boundary_pending(writer);
        self.replayed = owed.finish_replay(writer.store().ledger());
        self.backfill_replayed(
            writer.store(),
            deriver,
            std::mem::take(&mut replay.backfill),
        )?;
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
        if self.reader_config.is_none() {
            return self.tend_legacy(writer, wall_now);
        }
        self.observe_clock(wall_now)?;
        let unproven = self.aged_replacements(writer, wall_now);
        let verified = self.validation_result(writer, wall_now)?;
        let now = Instant::now();
        let captured: HashSet<_> = self
            .readers
            .iter()
            .filter(|r| r.captured_any)
            .map(|r| source_key(&r.source))
            .collect();
        for index in 0..self.readers.len() {
            let reader = &self.readers[index];
            if reader.parked {
                continue;
            }
            if let Some(watch) = reader.retired_watch {
                if self.readers[index].watch_growth(watch, writer.store(), now) {
                    let source = self.readers[index].source.clone();
                    if self.unretire(writer, &source, true)? {
                        transition::regrowth_alarm(writer, source);
                    }
                }
                continue;
            }
            if reader.capture.is_none() && (reader.pending.is_some() || reader.drain_to.is_some()) {
                return Err(halt("closed reader retains a capture obligation"));
            }
            let key = source_key(&reader.source);
            let Some(next) = self.rotation.successors.get(&key).cloned() else {
                continue;
            };
            if reader.dormant.is_some_and(|deadline| now < deadline) && verified != Some(index) {
                continue;
            }
            let fp = match Fingerprint::path(&reader.source) {
                Ok(fp) => fp,
                Err((SourceAnomalyKind::Missing, _)) => {
                    self.cleanup_missing(writer, index, wall_now)?;
                    continue;
                }
                Err((kind, detail)) => return Err(halt(format!("source {kind:?}: {detail}"))),
            };
            let cursor = writer
                .store()
                .cursor(&self.readers[index].source)
                .cloned()
                .ok_or_else(|| halt("reader cursor missing"))?;
            if fp.modified > wall_now {
                return Err(halt("source mtime is in the future"));
            }
            if fp.len < cursor.captured_through {
                return Err(halt("source shrank below durable cursor"));
            }
            if fp.len > cursor.captured_through {
                self.wake(writer, index)?;
                let reader = &mut self.readers[index];
                if reader
                    .rotated_at
                    .is_some_and(|at| now - at > OLD_GROWTH_ALARM)
                    && !reader.growth_alarmed
                {
                    reader.growth_alarmed = true;
                    writer.alarm(WriterAlarm::SourceStillGrowing {
                        source: reader.source.clone(),
                    });
                }
                reader.idle = None;
                reader.quiet = None;
                reader.observation = None;
                continue;
            }
            if !drained(&self.readers[index], &cursor) {
                self.readers[index].idle = None;
                self.readers[index].quiet = None;
                continue;
            }
            let reader = &mut self.readers[index];
            if reader
                .observation
                .as_ref()
                .is_some_and(|w| wall_now < w.observed_at)
            {
                reader.observation = None;
                reader.idle = None;
                reader.quiet = None;
            }
            let unchanged = reader
                .observation
                .as_ref()
                .is_some_and(|w| w.bound_to(&cursor) && w.fingerprint == fp);
            if unchanged && let Some(observation) = &mut reader.observation {
                if wall_now >= observation.observed_at {
                    observation.observed_at = wall_now;
                }
            }
            if reader.idle.as_ref().is_none_or(|(held, _)| *held != fp) {
                reader.quiet = None;
            }
            if !unchanged {
                reader.observation = None;
            }
            let idle_since = match &reader.idle {
                Some((held, since)) if *held == fp => *since,
                _ => now,
            };
            reader.idle = Some((fp.clone(), idle_since));
            let successor_captured = captured.contains(&source_key(&next.source));
            let quiet_since = match reader.quiet {
                Some((len, since)) if len == fp.len && successor_captured => since,
                _ => now,
            };
            reader.quiet = Some((fp.len, quiet_since));
            let retire = (next.proof.is_some() || unproven.contains_key(&key))
                && successor_captured
                && now - quiet_since >= RETIRE_QUIET;
            let sleep = self.reader_config.is_some_and(|c| c.dormant)
                && reader.dormant.is_none()
                && now - idle_since >= DORMANT_QUIET;
            let refresh = reader.persisted_at.is_none_or(|at| {
                wall_now
                    .duration_since(at)
                    .is_ok_and(|gap| gap >= WITNESS_REFRESH)
            });
            if retire || sleep || refresh || !unchanged {
                if verified == Some(index) {
                    if retire {
                        writer
                            .store()
                            .set_retired(&reader.source, true)
                            .map_err(halted("retire"))?;
                        if next.proof.is_none() {
                            tracing::info!(channel = self.channel, source = %reader.source.path.display(),
                                offset = cursor.captured_through, "[tui_o] cleanup retired drained source after long silence");
                        }
                        reader.retire(RetiredWatch::Path);
                    } else if sleep {
                        reader.capture = None;
                        reader.dormant = Some(now + DORMANT_POLL);
                    }
                } else if self.validation.is_none() {
                    self.start_validation(cursor, fp, wall_now);
                }
            }
            if let Some(deadline) = &mut self.readers[index].dormant {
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
        check_clock: &dyn Fn() -> SystemTime,
        source_open_verify: &mut Duration,
    ) -> Result<(), WriterAlarm> {
        let reader = &self.readers[index];
        let source = reader.source.clone();
        let failure = |detail: String| {
            if matches!(
                Fingerprint::path(&source),
                Err((SourceAnomalyKind::Missing, _))
            ) {
                WriterAlarm::HaltedMissingSource {
                    source: source.clone(),
                    detail,
                }
            } else {
                halt(detail)
            }
        };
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

    /// The retained FD proves the cursor reached the actual end, including any partial line.
    pub(super) fn retire_archived<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        index: usize,
    ) -> Result<bool, WriterAlarm> {
        let reader = &self.readers[index];
        let cursor = writer
            .store()
            .cursor(&reader.source)
            .cloned()
            .ok_or_else(|| halt("archive cursor missing"))?;
        if !self.archived_source(&reader.source) || !drained(reader, &cursor) {
            return Ok(false);
        }
        let Some(capture) = &reader.capture else {
            return Ok(false);
        };
        let Ok(fp) = capture.verify_eof(cursor.captured_through, &cursor.prefix_hash) else {
            return Ok(false);
        };
        if fp.modified > SystemTime::now()
            || !matches!(
                Fingerprint::path(&reader.source),
                Err((SourceAnomalyKind::Missing, _))
            )
        {
            return Ok(false);
        }
        writer
            .store()
            .set_retired(&reader.source, true)
            .map_err(halted("archive retire"))?;
        tracing::info!(channel = self.channel, source = %reader.source.path.display(),
            offset = cursor.captured_through, modified = ?fp.modified,
            "[tui_o] retired archived source at verified EOF");
        let watch = if self.reader_config.is_some() {
            RetiredWatch::Path
        } else {
            RetiredWatch::Expired
        };
        self.readers[index].retire(watch);
        Ok(true)
    }

    pub(super) fn cleanup_missing<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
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
        let missing = |detail: &str| {
            if matches!(
                Fingerprint::path(&reader.source),
                Err((SourceAnomalyKind::Missing, _))
            ) {
                WriterAlarm::HaltedMissingSource {
                    source: reader.source.clone(),
                    detail: detail.into(),
                }
            } else {
                halt(detail)
            }
        };
        let next = self.rotation.successors.get(&source_key(&reader.source));
        let observation = reader
            .observation
            .as_ref()
            .filter(|w| w.bound_to(cursor) && w.eligible(now));
        if !next.is_some_and(|next| next.proof.is_none())
            || !drained(reader, cursor)
            || !matches!(
                Fingerprint::path(&reader.source),
                Err((SourceAnomalyKind::Missing, _))
            )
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

    /// File age survives restart; the fingerprint and durable EOF must also stay quiet.
    fn aged_replacements<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        wall_now: SystemTime,
    ) -> HashMap<String, Fingerprint> {
        self.judge_replaced(writer);
        let now = Instant::now();
        self.readers
            .iter()
            .filter_map(|reader| {
                let (fingerprint, _) = reader.idle.as_ref()?;
                let cursor = writer.store().cursor(&reader.source)?;
                if self.aged_replacement_due(reader, now, wall_now)
                    && drained(reader, cursor)
                    && fingerprint.len == cursor.captured_through
                    && Fingerprint::path(&reader.source).ok().as_ref() == Some(fingerprint)
                {
                    Some((source_key(&reader.source), fingerprint.clone()))
                } else {
                    None
                }
            })
            .collect()
    }

    /// Retires quiet drained old sources whose hop is proven, alarms on growth and reader count, and
    /// watches retired ones.
    fn tend_legacy<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        wall_now: SystemTime,
    ) -> Result<(), WriterAlarm> {
        let now = Instant::now();
        let unproven = self.aged_replacements(writer, wall_now);
        let captured = self.readers.iter().filter(|r| r.captured_any);
        let captured: HashSet<String> = captured.map(|r| source_key(&r.source)).collect();
        let mut grew_back = Vec::new();
        for reader in &mut self.readers {
            if reader.parked {
                continue;
            }
            if let Some(watch) = reader.retired_watch {
                if reader.watch_growth(watch, writer.store(), now) {
                    grew_back.push(reader.source.clone());
                }
                continue;
            }
            let Some(capture) = reader.capture.as_ref() else {
                continue;
            };
            let Ok(len) = capture.file_len() else {
                continue;
            };
            let through = capture.captured_through();
            let successor = self.rotation.successors.get(&source_key(&reader.source));
            let Some(successor) = successor else {
                continue;
            };
            let successor_captured = captured.contains(&source_key(&successor.source));
            let aged = unproven.get(&source_key(&reader.source));
            let proven = successor.proof.is_some() || aged.is_some();
            let drained = through == len && reader.pending.is_none();
            let fingerprint = capture.fingerprint().ok();
            reader.idle = fingerprint
                .filter(|fp| drained && fp.len == through)
                .map(|fp| {
                    let since = reader
                        .idle
                        .as_ref()
                        .filter(|(held, _)| *held == fp)
                        .map_or(now, |(_, since)| *since);
                    (fp, since)
                });
            let grew = reader.quiet.is_some_and(|(held, _)| held != len);
            let late = reader
                .rotated_at
                .is_some_and(|at| now - at > OLD_GROWTH_ALARM);
            if grew && late && !reader.growth_alarmed {
                reader.growth_alarmed = true;
                let source = reader.source.clone();
                writer.alarm(WriterAlarm::SourceStillGrowing { source });
            }
            let since = match reader.quiet {
                Some((held, since)) if held == len && successor_captured => since,
                _ => now,
            };
            reader.quiet = Some((len, since));
            if proven && successor_captured && drained && now - since >= RETIRE_QUIET {
                if let Some(expected) = aged {
                    let cursor = writer
                        .store()
                        .cursor(&reader.source)
                        .ok_or_else(|| halt("aged reader cursor missing"))?;
                    let verified = capture
                        .verify_eof(cursor.captured_through, &cursor.prefix_hash)
                        .map_err(|e| halt(format!("aged EOF validation: {e}")))?;
                    if &verified != expected
                        || Fingerprint::path(&reader.source).ok().as_ref() != Some(&verified)
                    {
                        reader.idle = None;
                        continue;
                    }
                }
                let retired = writer.store().set_retired(&reader.source, true);
                retired.map_err(halted("retire"))?;
                if successor.proof.is_none() {
                    tracing::info!(channel = self.channel, source = %reader.source.path.display(),
                        offset = through, "[tui_o] cleanup retired drained source after long silence");
                }
                let until = now + RETIRED_WATCH;
                let watch = if Fingerprint::path(&reader.source).is_ok() {
                    RetiredWatch::PathUntil(until)
                } else {
                    RetiredWatch::Descriptor(until)
                };
                reader.retire(watch);
            }
        }
        for source in grew_back {
            if self.unretire(writer, &source, true)? {
                transition::regrowth_alarm(writer, source);
            }
        }
        self.publish_reader_count(writer);
        Ok(())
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
        && reader.pending.is_none()
        && reader.drain_to.is_none()
        && reader.capture.as_ref().is_none_or(|c| {
            c.captured_through() == cursor.captured_through
                && c.read_through() == cursor.captured_through
        })
}

fn missing_reader(reader: &Reader) -> bool {
    reader.capture.is_none() && reader.retired_watch.is_none()
}
