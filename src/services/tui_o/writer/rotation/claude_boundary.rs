use super::fork_lineage::{Class, RowIds};
use super::*;
use crate::services::claude_tui::source_verify::FirstRecord;
use crate::services::tui_o::shadow::capture::VerifiedPrefix;
use crate::services::tui_o::shadow::identity::classify_with_version;
use crate::services::tui_o::store::rotation::{BoundaryEvidence, HotCandidate};

impl<B: BindingEvents> Sources<B> {
    pub(super) fn plan_refinement(
        &self,
        store: &ChannelStore,
        event: &BindingEvent,
        source: &SourceId,
        parent_hint: Option<&SourceId>,
    ) -> Result<Option<RefinedLink>, WriterAlarm> {
        let Some(link) = self.rotation.link(source).filter(|l| {
            l.hot_candidate.is_some() && matches!(l.boundary, Boundary::Pending { .. })
        }) else {
            return Ok(None);
        };
        let mut event = event.clone();
        if let BindingRecord::Bound {
            new: BindingTarget::Source(new),
            parent_hint: parent,
            ..
        } = &mut event.record
        {
            *new = source.clone();
            *parent = parent_hint.cloned();
        }
        store
            .plan_provisional_hot_link(link, &event)
            .map_err(halted("explicit boundary refinement"))
    }

    pub(super) async fn reevaluate_boundaries<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        replay: bool,
        select: impl Fn(&SourceId) -> bool,
    ) -> Result<(), WriterAlarm> {
        let pending: Vec<_> = self
            .rotation
            .links
            .values()
            .filter(|link| {
                link.hot_candidate.is_some()
                    && matches!(link.boundary, Boundary::Pending { .. })
                    && select(&link.source)
            })
            .cloned()
            .collect();
        if pending.is_empty() {
            return Ok(());
        }
        self.flush(writer)?;
        let Some((_, events)) = self.read_log(writer, 0)? else {
            return Ok(());
        };
        let committed_seq = events.last().map_or(0, |event| event.seq);
        #[cfg(all(any(test, feature = "test-support"), unix))]
        boundary_pause("snapshot");
        for link in pending {
            let Some((from, evidence)) = self
                .boundary_proof(writer, &link, &events, deriver, replay)
                .await?
            else {
                continue;
            };
            let admitted = crate::services::tui_prompt_dedupe::binding_events::admit_committed_seq(
                self.channel,
                committed_seq,
                || {
                    #[cfg(all(any(test, feature = "test-support"), unix))]
                    boundary_pause("handoff");
                    writer.store().resolve_automatic_boundary(
                        &link.source,
                        from,
                        evidence,
                        |cursor| {
                            deriver.restart_projection().parent_prefix(
                                &cursor.source,
                                cursor.captured_through,
                                cursor.prefix_hash.clone(),
                            )
                        },
                    )
                },
            )
            .map_err(|error| halt(format!("binding boundary admission: {error}")))?;
            let Some(resolved) = admitted else {
                continue;
            };
            if !resolved.map_err(halted("automatic boundary"))? {
                continue;
            }
            self.rotation = writer.store().rotation().map_err(halted("rotation"))?;
            if replay {
                self.replay_boundary(writer, deriver, owed, &link.source)
                    .await?;
            }
        }
        Ok(())
    }

    async fn verify_child(
        &mut self,
        child: &Cursor,
        stamp: Option<&Fingerprint>,
    ) -> Result<bool, WriterAlarm> {
        let Some(stamp) = stamp else { return Ok(false) };
        let mut reader = self
            .readers
            .iter_mut()
            .find(|reader| reader.source == child.source);
        let through = child.captured_through;
        let hash = child.prefix_hash.clone();
        if let Some(prefix) = reader.as_ref().and_then(|r| r.verified_child.as_ref())
            && prefix.matches(stamp, through, &hash)
        {
            return Ok(true);
        }
        let cached = reader
            .as_mut()
            .and_then(|reader| reader.verified_child.take());
        let source = child.source.clone();
        let checked = tokio::task::spawn_blocking(move || {
            if !verified_first(&source) {
                return None;
            }
            VerifiedPrefix::read(&source, through, &hash, cached.map(|p| (p, ())), || ())
                .map(|pair| pair.0)
        })
        .await
        .map_err(|error| halt(format!("child scan: {error}")))?;
        let checked = checked.filter(|prefix| prefix.stamp() == stamp);
        let valid = checked.is_some();
        if let Some(reader) = reader {
            reader.verified_child = checked;
        }
        Ok(valid)
    }

    async fn boundary_proof<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        link: &SourceLink,
        events: &[BindingEvent],
        deriver: &mut UnitDeriver,
        replay: bool,
    ) -> Result<Option<(u64, BoundaryEvidence)>, WriterAlarm> {
        let Some(candidate) = &link.hot_candidate else {
            return Ok(None);
        };
        let valid_event = events
            .iter()
            .find(|event| event.seq == link.seq)
            .is_some_and(|event| {
                event.channel_id == candidate.channel
                    && event.channel_id == self.channel
                    && event.provider == ShadowProvider::Claude
                    && event.provider == self.provider
                    && event.tmux_session == candidate.pane
                    && event.execution_nonce == candidate.nonce
                    && matches!(&event.record, BindingRecord::Bound { old: Some(old), cause: BindingCause::Unknown, .. }
                        if *old == candidate.parent && *old != link.source)
                    && event.resolved_source(events)
                        .is_ok_and(|bound| bound.is_some_and(|(source, _)| *source == link.source))
            });
        let superseded = events.iter().any(|event| {
            event.seq > link.seq
                && matches!(
                    &event.record,
                    BindingRecord::Bound { new: BindingTarget::Source(source), cause, .. }
                        if !matches!(cause, BindingCause::Unknown | BindingCause::SameSessionVerified) && *source == link.source
                )
        });
        if !valid_event || superseded || link.source.session_id.is_empty() {
            return Ok(None);
        }
        let Some(from) = parent_from(&self.rotation, &candidate.parent) else {
            return Ok(None);
        };
        let (Some(parent), Some(child)) = (
            writer.store().cursor(&candidate.parent).cloned(),
            writer.store().cursor(&link.source).cloned(),
        ) else {
            return Ok(None);
        };
        let projection = deriver.restart_projection();
        let Some((parent_through, parent_hash)) =
            projection.parent_prefix(&parent.source, parent.captured_through, parent.prefix_hash)
        else {
            return Ok(None);
        };
        let drained = self
            .rotation
            .successors
            .get(&source_key(&candidate.parent))
            .filter(|next| next.source == link.source && next.seq == Some(link.seq))
            .is_some_and(|next| next.drain_to.is_none_or(|to| parent_through >= to));
        if !drained || child.captured_through > LINEAGE_SCAN_CAP_BYTES {
            return Ok(None);
        }
        let cuts = projection.cuts(&candidate.parent, parent_through);
        let restart = crate::services::tui_o::store::restart_end::subscribe(self.channel);
        let child_file = Fingerprint::path(&child.source).ok();
        if child.retired {
            if !cfg!(unix)
                || child_file.is_none()
                || !matches!(
                    self.read_lineage(
                        writer.store(),
                        &child.source,
                        (
                            child.captured_through,
                            child.prefix_hash.clone(),
                            Vec::new()
                        ),
                        true,
                    )
                    .await?,
                    std::task::Poll::Ready(true)
                )
            {
                return Ok(None);
            }
        } else if !self.verify_child(&child, child_file.as_ref()).await? {
            return Ok(None);
        }
        let live_parent = parent.retired
            && replay
            && !child.retired
            && self.native.is_some()
            && writer.store().has_partial_spool(&candidate.parent);
        let std::task::Poll::Ready(_) = self
            .read_lineage(
                writer.store(),
                &candidate.parent,
                (parent_through, parent_hash.clone(), cuts),
                parent.retired && !live_parent,
            )
            .await?
        else {
            return Ok(None);
        };
        if restart.has_changed().unwrap_or(true)
            || child_file != Fingerprint::path(&child.source).ok()
        {
            return Ok(None);
        }
        let Some(lineage) = self.lineage.get(&source_key(&candidate.parent)) else {
            if live_parent && renumbered::source_missing(&candidate.parent) {
                return Err(renumbered::halt_if_missing(
                    &candidate.parent,
                    "automatic boundary requires the missing parent prefix",
                ));
            }
            return Ok(None);
        };
        let mut scratch = UnitDeriver::new(self.channel, self.provider);
        let (mut anchor, mut novel, mut invalid) = (false, None, false);
        writer
            .store()
            .for_each_frame_with_ledger(&link.source, |frame, identity_version, ledger| {
                if novel.is_some() || invalid {
                    return;
                }
                let SpoolFrame::Record(record) = frame else {
                    invalid = true;
                    return;
                };
                if child.retired
                    && record.start == 0
                    && (record.physical()
                        || !matches!(
                            FirstRecord::complete(&record.line),
                            FirstRecord::Session(session) if session == child.source.session_id
                        ))
                {
                    invalid = true;
                    return;
                }
                let Some(row) = RowIds::of(self.provider, &record.line) else {
                    invalid = true;
                    return;
                };
                if row.is_empty() {
                    return;
                }
                match lineage.native_class(self.provider, &record.line, from) {
                    Class::Inherited => {
                        let derived = scratch.derive_with_version(&record, identity_version);
                        let mut units = HashMap::<_, Vec<_>>::new();
                        for work in derived {
                            let key = match &work {
                                Derived::Piece(p) | Derived::Image(p, _) => p.unit_key.clone(),
                                Derived::Excluded { unit_key, .. } => unit_key.clone(),
                                Derived::Blocked { .. } | Derived::SkipResumeChrome { .. } => {
                                    invalid = true;
                                    return;
                                }
                            };
                            units.entry(key).or_default().push(work);
                        }
                        anchor |= units
                            .values()
                            .any(|work| work.iter().all(|d| super::super::owed::acked(ledger, d)));
                    }
                    Class::New => {
                        let value = serde_json::from_slice(&record.line).unwrap_or_default();
                        let native = classify_with_version(self.provider, &value, identity_version)
                            .iter()
                            .any(|fact| {
                                matches!(
                                    fact,
                                    RecordFact::Unit(..)
                                        | RecordFact::Prompt(..)
                                        | RecordFact::Assistant
                                )
                            });
                        if native {
                            if anchor {
                                novel = Some(record.start);
                            } else {
                                invalid = true;
                            }
                        }
                    }
                    _ => invalid = true,
                }
            })
            .map_err(halted("pending boundary spool"))?;
        Ok(novel.filter(|_| !invalid).map(|from| {
            (
                from,
                BoundaryEvidence {
                    candidate: candidate.clone(),
                    seq: link.seq,
                    through: child.captured_through,
                    prefix_hash: child.prefix_hash,
                    parent_through,
                    parent_hash,
                },
            )
        }))
    }

    pub(in crate::services::tui_o::writer) async fn capture_async<
        P: DiscordPort,
        L: DeliveryLease,
        A: AlarmSink,
    >(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
    ) -> Result<(), WriterAlarm> {
        self.replay_projection = deriver.replay_projection();
        if self.checkpoint.is_none() {
            return Ok(());
        }
        #[cfg(all(any(test, feature = "test-support"), unix))]
        boundary_pause("capture");
        for source in std::mem::take(&mut self.refined) {
            self.replay_boundary(writer, deriver, owed, &source).await?;
        }
        self.flush(writer)?;
        let mut evaluated = HashSet::new();
        let mut left: Vec<usize> = (0..self.readers.len()).collect();
        while let Some(at) = left.iter().position(|&index| !self.held(index)) {
            let index = left.remove(at);
            self.capture_one(writer, deriver, owed, index).await?;
            let reader = &self.readers[index];
            if self.rotation.successors.contains_key(&reader.key)
                && self
                    .rotation
                    .links
                    .get(&reader.key)
                    .is_some_and(|link| link.hot_candidate.is_some())
            {
                let source = reader.source.clone();
                self.reevaluate_boundaries(writer, deriver, owed, true, |s| *s == source)
                    .await?;
                evaluated.insert(source);
            }
        }
        self.reevaluate_boundaries(writer, deriver, owed, true, |source| {
            !evaluated.contains(source)
        })
        .await?;
        self.flush(writer)?;
        self.reconcile_boundary_pending(writer, deriver, owed, false)
            .await
    }

    fn held(&self, index: usize) -> bool {
        let source = &self.readers[index].source;
        self.refined.contains(source)
            || self.readers.iter().any(|reader| {
                reader.drain_to.is_some()
                    && (reader.reading() || self.reader_config.is_some())
                    && self
                        .rotation
                        .successors
                        .get(&reader.key)
                        .is_some_and(|next| next.source == *source)
            })
    }
}

pub(super) fn candidate(event: &BindingEvent, parent: &SourceId) -> HotCandidate {
    HotCandidate {
        channel: event.channel_id,
        pane: event.tmux_session.clone(),
        nonce: event.execution_nonce.clone(),
        parent: parent.clone(),
    }
}

pub(super) fn parent_from(rotation: &Rotation, parent: &SourceId) -> Option<u64> {
    match rotation.link(parent).map(|link| &link.boundary) {
        None => Some(0),
        Some(Boundary::Owed { from }) => Some(*from),
        _ => None,
    }
}

fn verified_first(source: &SourceId) -> bool {
    #[cfg(unix)]
    use crate::services::claude_tui::source_verify::OpenedTranscript;
    use crate::services::claude_tui::source_verify::observe_transcript;
    #[cfg(unix)]
    use crate::services::cluster::stream_relay::SourceFileIdentity;
    #[cfg(unix)]
    use crate::services::tui_o::shadow::capture::{FileMatch, file_match};
    match observe_transcript(&source.path) {
        #[cfg(unix)]
        Ok(OpenedTranscript::Opened {
            file: SourceFileIdentity::Unix { dev, ino },
            first: FirstRecord::Session(session),
        }) => session == source.session_id && file_match(source, (dev, ino)) != FileMatch::Other,
        _ => false,
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
type BoundaryPause = (&'static str, Box<dyn FnOnce()>);
#[cfg(all(any(test, feature = "test-support"), unix))]
thread_local! {
    static BOUNDARY_PAUSE: std::cell::RefCell<Option<BoundaryPause>> = const { std::cell::RefCell::new(None) };
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) fn boundary_pause(point: &str) {
    let pause = BOUNDARY_PAUSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|(at, _)| *at == point) {
            slot.take().map(|(_, pause)| pause)
        } else {
            None
        }
    });
    if let Some(pause) = pause {
        pause();
    }
}
#[cfg(all(any(test, feature = "test-support"), unix))]
impl<B: BindingEvents> Sources<B> {
    pub fn with_boundary_pause<R>(
        point: &'static str,
        pause: impl FnOnce() + 'static,
        run: impl FnOnce() -> R,
    ) -> R {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                BOUNDARY_PAUSE.with(|slot| slot.borrow_mut().take());
            }
        }
        BOUNDARY_PAUSE.with(|slot| *slot.borrow_mut() = Some((point, Box::new(pause))));
        let _reset = Reset;
        run()
    }
}
