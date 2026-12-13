//! Which spooled records are owed. Live capture and spool resume share this one decision; only
//! the collector that receives the derived work differs.

use std::collections::VecDeque;

use super::{
    BindingEvent, BindingEvents, BindingRecord, BindingTarget, Boundary, CaptureBatch,
    CleanupWitness, Derived, Fingerprint, Instant, RetiredWatch, SourceCapture, Sources,
    SystemTime, UnitDeriver, claude_boundary,
    fork_lineage::{Class, RowIds},
};
use crate::services::tui_o::shadow::{CapturedRecord, SourceId};
use crate::services::tui_o::store::rotation::SourceLink;
use crate::services::tui_o::store::spool::source_key;

#[cfg(unix)]
mod observe_memo;
#[cfg(unix)]
use super::super::input_facts::native::receipt_note::{held, held_pending, unbound};

/// Receives every owed record with its stored source, even when derivation yields nothing.
pub trait Owe {
    fn owe(&mut self, source: &SourceId, record: &CapturedRecord, derived: Vec<Derived>);
    fn finish_replay(
        &mut self,
        ledger: &crate::services::tui_o::store::ledger::LedgerState,
    ) -> super::super::ReplaySummary;
}

impl Owe for VecDeque<Derived> {
    fn owe(&mut self, _: &SourceId, _: &CapturedRecord, derived: Vec<Derived>) {
        self.extend(derived);
    }

    fn finish_replay(
        &mut self,
        ledger: &crate::services::tui_o::store::ledger::LedgerState,
    ) -> super::super::ReplaySummary {
        super::super::replay::filter(ledger, |keep| self.retain(keep))
    }
}

impl<B: BindingEvents> Sources<B> {
    /// Derives a record unless the source's boundary withholds it or its parent already has it.
    pub(super) fn owe(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: &SourceId,
        record: &CapturedRecord,
        identity_version: u32,
    ) {
        #[cfg(unix)]
        if let Some(native) = &mut self.native {
            native.append(source, record);
        }
        let key = self.owe_key(source);
        self.owe_frame(
            deriver,
            owed,
            (source, &key),
            record,
            (identity_version, None),
        );
    }

    pub(super) fn owe_with_binding_log(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        (source, key): (&SourceId, &str),
        record: &CapturedRecord,
        (identity_version, bindings): (u32, Option<&[BindingEvent]>),
        physical: Option<super::super::input_notices::NoticeOrigin>,
    ) {
        let mut derive = || {
            deriver.derive_owed(
                (source, key),
                record,
                identity_version,
                || {
                    if let Some(origin) = physical.clone() {
                        return Ok(origin);
                    }
                    match bindings {
                        Some(events) => self.notice_origin_from(source, record, events, false),
                        None => self.notice_origin(source, record),
                    }
                },
                || {
                    if physical.is_some() {
                        return None;
                    }
                    let read = |events: &[BindingEvent]| {
                        self.notice_origin_from(source, record, events, true)
                            .ok()
                            .map(|origin| (origin.logical_session, origin.execution_nonce))
                    };
                    match bindings {
                        Some(events) => read(events),
                        None => read(&self.bindings.binding_events_since(self.channel, 0).ok()?),
                    }
                },
            )
        };
        let Some(link) = self.rotation.links.get(key) else {
            return owed.owe(source, record, derive());
        };
        match link.boundary {
            Boundary::Pending { .. } => {}
            Boundary::Owed { from } => {
                if record.start >= from {
                    let derived = match self.masked(link, record) {
                        Ok(false) => derive(),
                        Ok(true) => return,
                        Err(reason) => vec![Derived::Blocked {
                            reason: reason.into(),
                        }],
                    };
                    owed.owe(source, record, derived);
                }
            }
            Boundary::Undecided => {
                let row = RowIds::of(self.provider, &record.line);
                if row.as_ref().is_some_and(RowIds::is_empty) {
                    return;
                }
                let parent = link.parent.as_ref();
                let lineage = parent.and_then(|parent| self.lineage.get(&source_key(parent)));
                let class = row.zip(lineage).map(|(row, lineage)| lineage.class(&row));
                match class {
                    Some(Class::Inherited) => {
                        self.prefix_seen.insert(key.to_owned());
                    }
                    Some(Class::New) if self.prefix_seen.contains(key) => {
                        owed.owe(source, record, derive());
                        self.decide(key, Boundary::Owed { from: record.start });
                    }
                    _ => self.pend(key, record.start),
                }
            }
        }
    }

    pub(crate) fn notice_origin(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
    ) -> Result<super::super::input_notices::NoticeOrigin, String> {
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        self.notice_origin_from(source, record, &events, false)
    }

    #[cfg(unix)]
    fn classifier_owner(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
    ) -> Option<(String, String)> {
        let events = self.bindings.binding_events_since(self.channel, 0).ok()?;
        let origin = self
            .notice_origin_from(source, record, &events, true)
            .ok()?;
        Some((origin.logical_session, origin.execution_nonce))
    }

    fn notice_origin_from(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
        events: &[BindingEvent],
        single_execution: bool,
    ) -> Result<super::super::input_notices::NoticeOrigin, String> {
        let refreshed = events.iter().any(|event| {
            self.checkpoint.is_some_and(|seq| event.seq <= seq)
                && event.source_refresh().is_some_and(|(_, new)| new == source)
        });
        let attached = |bound: &SourceId| {
            bound == source
                || (refreshed && crate::services::tui_o::shadow::capture::same_file(bound, source))
        };
        let matches_source = |event: &super::BindingEvent| match &event.record {
            BindingRecord::Bound {
                new: BindingTarget::Source(bound),
                ..
            } => attached(bound),
            BindingRecord::Bound {
                new: BindingTarget::Pending { .. },
                ..
            } => events.iter().any(|resolved| {
                matches!(&resolved.record, BindingRecord::Resolved { resolves_seq, source: bound }
                    if *resolves_seq == event.seq && attached(bound))
            }),
            _ => false,
        };
        // Root sources predate rotation links; their first exact binding is the attachment proof.
        let event = match self.rotation.link(source) {
            Some(link) => events.iter().find(|event| event.seq == link.seq),
            None => events.iter().find(|event| matches_source(event)),
        }
        .ok_or("input notice original binding is missing")?;
        if !matches_source(event)
            || event.channel_id != self.channel
            || event.provider != self.provider
            || event.tmux_session.trim().is_empty()
            || event.execution_nonce.trim().is_empty()
            || event.seq == 0
        {
            return Err("input notice binding belongs to another owner".into());
        }
        if single_execution {
            let other_execution = |other: &BindingEvent| {
                other.channel_id != event.channel_id
                    || other.provider != event.provider
                    || other.tmux_session != event.tmux_session
                    || other.execution_nonce != event.execution_nonce
            };
            let pending_same_source = |other: &BindingEvent| {
                matches!(&other.record,
                    BindingRecord::Bound { new: BindingTarget::Pending {
                        payload_session_id, payload_transcript_path
                    }, .. }
                        if payload_session_id == &source.session_id
                            && payload_transcript_path == &source.path)
            };
            if events
                .iter()
                .enumerate()
                .any(|(index, row)| row.seq != index as u64 + 1)
                || events.iter().any(|row| {
                    other_execution(row) && (matches_source(row) || pending_same_source(row))
                })
            {
                return Err("classifier execution is not unique".into());
            }
        }
        Ok(super::super::input_notices::NoticeOrigin {
            record: crate::services::tui_o::shadow::SourceRange {
                source: source.clone(),
                start: record.start,
                end: record.end,
            },
            logical_session: event.tmux_session.clone(),
            binding_seq: event.seq,
            execution_nonce: event.execution_nonce.clone(),
        })
    }

    /// Masks only identities consumed within the parent's publishing responsibility.
    /// Root/adopted parents retain their existing from-zero policy.
    fn masked(&self, link: &SourceLink, record: &CapturedRecord) -> Result<bool, &'static str> {
        if link.hot_candidate.is_some() {
            let compare = || {
                let parent = link.parent.as_ref()?;
                let from = claude_boundary::parent_from(&self.rotation, parent)?;
                let lineage = self.lineage.get(&source_key(parent))?;
                let row = RowIds::of(self.provider, &record.line)?;
                if row.is_empty() {
                    return Some(false);
                }
                match lineage.native_class(self.provider, &record.line, from) {
                    Class::Inherited => Some(true),
                    Class::New => Some(false),
                    Class::Unidentified => None,
                }
            };
            return compare().ok_or("automatic parent content comparison failed");
        }
        let Some(parent) = link.parent.as_ref() else {
            return Ok(false);
        };
        let parent_link = self.rotation.link(parent).map(|l| &l.boundary);
        let from = match parent_link {
            None => 0,
            Some(Boundary::Owed { from }) => *from,
            _ => return Ok(false),
        };
        let Some(lineage) = self.lineage.get(&source_key(parent)) else {
            return Ok(false);
        };
        Ok(RowIds::of(self.provider, &record.line).is_some_and(|row| {
            !row.is_empty() && lineage.class_from(&row, from) == Class::Inherited
        }))
    }
}

pub(super) struct Reader {
    pub(super) source: SourceId,
    pub(super) key: String,
    /// Retained only while reading or explicitly watching a retired descriptor.
    pub(super) capture: Option<SourceCapture>,
    /// A batch the full spool refused; it is retried before the source is read again.
    pub(super) pending: Option<CaptureBatch>,
    pub(super) captured_any: bool,
    /// Last length seen and since when it held after the successor's first record.
    pub(super) quiet: Option<(u64, Instant)>,
    pub(super) rotated_at: Option<Instant>,
    pub(super) growth_alarmed: bool,
    pub(super) retired_watch: Option<RetiredWatch>,
    /// The old source's length at its rotation; its successor waits until it is read and spooled.
    pub(super) drain_to: Option<u64>,
    pub(super) dormant: Option<Instant>,
    pub(super) idle: Option<(Fingerprint, Instant)>,
    pub(super) observation: Option<CleanupWitness>,
    pub(super) persisted_at: Option<SystemTime>,
    pub(super) parked: bool,
    pub(super) age: Option<super::reader_count::AgeObservation>,
}
impl Reader {
    pub(super) fn new(source: SourceId, capture: Option<SourceCapture>) -> Self {
        Self {
            key: source_key(&source),
            source,
            capture,
            pending: None,
            captured_any: false,
            quiet: None,
            rotated_at: None,
            growth_alarmed: false,
            retired_watch: None,
            drain_to: None,
            dormant: None,
            idle: None,
            observation: None,
            persisted_at: None,
            parked: false,
            age: None,
        }
    }

    pub(super) fn reading(&self) -> bool {
        self.capture.is_some() && self.retired_watch.is_none()
    }

    pub(super) fn backlog_end(&self) -> Option<u64> {
        let capture = self
            .capture
            .as_ref()
            .filter(|_| self.retired_watch.is_none());
        capture.and_then(|capture| capture.file_len().ok())
    }
}

#[cfg(unix)]
struct QuietOffer {
    origin: super::super::input_notices::NoticeOrigin,
    binding_tail: u64,
    capture: Fingerprint,
    devices: Vec<u64>,
    registry_revisions: Vec<u64>,
}

#[derive(Default)]
pub(super) struct NativeSources {
    #[cfg(unix)]
    seeds: std::collections::HashMap<SourceId, observe_memo::Seed>,
    #[cfg(unix)]
    revision: u64,
    anchors: super::super::reply_anchor::Anchors,
    gauge: crate::services::process_boot::Gauge<
        { crate::services::process_boot::cache::NATIVE_SOURCES },
    >,
}

pub(super) fn open_native(
    native: &mut Option<NativeSources>,
    channel: u64,
    provider: crate::services::tui_o::shadow::ShadowProvider,
    cursor: &crate::services::tui_o::store::spool::Cursor,
) -> std::io::Result<SourceCapture> {
    #[cfg(unix)]
    if let Some(native) = native {
        let binding = crate::services::tui_o::shadow::SourceBinding {
            channel_id: channel,
            provider,
            source: cursor.source.clone(),
        };
        let (capture, seed) = super::super::input_facts::native::Projection::reopen(
            binding,
            cursor.captured_through,
            &cursor.prefix_hash,
        )?;
        native.anchors.track(&cursor.source);
        native
            .seeds
            .insert(cursor.source.clone(), observe_memo::Seed::new(seed));
        native.measure();
        return Ok(capture);
    }
    let _ = (native, channel, provider);
    SourceCapture::reopen(
        cursor.source.clone(),
        cursor.captured_through,
        &cursor.prefix_hash,
    )
}

pub(super) fn reopen_native(
    native: &mut Option<NativeSources>,
    channel: u64,
    provider: crate::services::tui_o::shadow::ShadowProvider,
    cursor: &crate::services::tui_o::store::spool::Cursor,
) -> Result<SourceCapture, super::Reopen> {
    open_native(native, channel, provider, cursor).map_err(|error| match error.kind() {
        std::io::ErrorKind::InvalidData => super::Reopen::Changed,
        _ => super::Reopen::Unread(error),
    })
}

impl NativeSources {
    /// Ends a source's seed, so nothing is observed from it until the source is opened again.
    pub(super) fn end(&mut self, source: &SourceId) {
        #[cfg(unix)]
        self.seeds.remove(source);
        #[cfg(not(unix))]
        let _ = source;
        self.measure();
    }

    /// Reports seeds, their projected facts and anchors to the process memory samples.
    fn measure(&self) {
        let (mut entries, mut bytes) = self.anchors.size();
        #[cfg(unix)]
        for seed in self.seeds.values() {
            let (facts, fact_bytes) = seed.projection().map_or((0, 0), |p| p.size());
            entries += 1 + facts;
            bytes += size_of::<(SourceId, observe_memo::Seed)>() + fact_bytes;
        }
        self.gauge.set(entries, bytes);
    }
}

#[cfg(unix)]
impl NativeSources {
    /// Runs and their anchors for the source as analysed, once no receipt is left to record.
    fn settle_anchors(
        &self,
        (channel, devices): (u64, &[u64]),
        source: &SourceId,
        (registrations, revisions): (Vec<super::super::input_facts::native::Registration>, &[u64]),
    ) -> bool {
        self.measure();
        let Some(seed) = self.seeds.get(source) else {
            return false;
        };
        let Ok(projection) = seed.projection() else {
            return false;
        };
        let prepared = std::cell::OnceCell::new();
        let registrations = || {
            prepared
                .get_or_init(|| {
                    registrations
                        .iter()
                        .filter(|r| r.ticket.channel_id == channel && !r.not_sent)
                        .cloned()
                        .map(|r| super::super::input_facts::native::with_devices(r, devices))
                        .collect::<Vec<_>>()
                })
                .as_slice()
        };
        let generation = (revisions, channel, devices);
        let used = observe_memo::Use::Anchored;
        let Ok(stamp) = seed.stamp(used, generation, registrations) else {
            return false;
        };
        let key = (
            projection.through(),
            format!("{}:{devices:?}", stamp.fingerprint),
        );
        self.anchors
            .settle(source, key, || projection.memberships(registrations()))
    }

    fn append(&mut self, source: &SourceId, record: &CapturedRecord) {
        if let Some(seed) = self.seeds.get_mut(source) {
            seed.append(record);
        }
    }

    fn observe(
        &self,
        (channel, devices): (u64, &[u64]),
        source: &SourceId,
        origin: &super::super::input_notices::NoticeOrigin,
        snapshot: super::super::actor::native_input::Snapshot,
        raw: Option<&super::super::input_facts::native::terminal::RawWitness>,
        classifier_owner: impl FnOnce() -> Option<(String, String)>,
    ) -> Result<
        (
            super::super::input_facts::native::Observation,
            Vec<super::super::input_facts::native::Barrier>,
        ),
        String,
    > {
        use super::super::input_facts::native::Observation;
        let seed = self.seeds.get(source).ok_or("native prefix absent")?;
        let projection = seed.projection()?;
        let binding = crate::services::tui_o::shadow::SourceBinding {
            channel_id: channel,
            provider: crate::services::tui_o::shadow::ShadowProvider::Claude,
            source: source.clone(),
        };
        unbound(&binding, &snapshot.registrations, devices);
        let prepared = std::cell::OnceCell::new();
        let registrations = || {
            prepared
                .get_or_init(|| {
                    snapshot
                        .registrations
                        .iter()
                        .filter(|r| r.ticket.channel_id == channel)
                        .cloned()
                        .map(|r| super::super::input_facts::native::with_devices(r, devices))
                        .filter(|r| r.ticket.source.is_none() || r.matches(&binding))
                        .collect::<Vec<_>>()
                })
                .as_slice()
        };
        let generation = (snapshot.registry_revisions.as_slice(), channel, devices);
        let stamp = seed.stamp(observe_memo::Use::Observed, generation, registrations)?;
        let (evidence, barriers, mut receipts) =
            seed.analyzed(registrations, stamp.spelled, raw)?;
        if projection.has_classifier_task()
            && let Some((pane, nonce)) = classifier_owner()
        {
            receipts.extend(projection.classifier_receipts(registrations(), (&pane, &nonce)));
        }
        Ok((
            Observation {
                binding,
                devices: devices.to_vec(),
                generation: snapshot.generation,
                binding_seq: origin.binding_seq,
                revision: self.revision,
                through: projection.through(),
                registrations_fingerprint: stamp.fingerprint,
                terminal: raw.cloned(),
                evidence,
                receipts,
            },
            barriers,
        ))
    }
}

#[cfg(unix)]
impl<B: BindingEvents> Sources<B> {
    pub(in crate::services::tui_o::writer) fn notice_projection(
        &self,
        cursor: &crate::services::tui_o::store::spool::Cursor,
        stamp: &crate::services::tui_o::shadow::capture::Fingerprint,
    ) -> Option<&super::super::input_facts::native::Projection> {
        let reader = self.readers.iter().find(|r| r.source == cursor.source)?;
        let capture = reader.capture.as_ref()?;
        let seed = self
            .native
            .as_ref()?
            .seeds
            .get(&cursor.source)?
            .projection()
            .ok()?;
        (seed.through() == cursor.captured_through
            && capture.captured_through() == cursor.captured_through
            && capture.prefix_hash() == cursor.prefix_hash
            && capture.fingerprint().ok().as_ref() == Some(stamp))
        .then_some(seed)
    }
}

impl<B: BindingEvents> Sources<B> {
    /// The reply anchors this channel's native sources settle, when native inputs are read.
    pub(crate) fn reply_anchors(&self) -> Option<super::super::reply_anchor::Anchors> {
        self.native.as_ref().map(|native| native.anchors.clone())
    }

    pub fn with_native_inputs(mut self, enabled: bool) -> Self {
        if enabled && self.provider == crate::services::tui_o::shadow::ShadowProvider::Claude {
            self.native = Some(NativeSources::default());
        }
        self
    }

    pub(super) fn reopen_native(
        &mut self,
        cursor: &crate::services::tui_o::store::spool::Cursor,
    ) -> Result<SourceCapture, super::Reopen> {
        reopen_native(&mut self.native, self.channel, self.provider, cursor)
    }

    /// Inputs reduced by every native seed of this channel, for the cost tests.
    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn native_reductions(&self) -> usize {
        let seeds = self.native.iter().flat_map(|native| native.seeds.values());
        seeds.map(observe_memo::Seed::reduced).sum()
    }

    #[cfg(unix)]
    fn native_origin(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
        target: Option<&serde_json::Value>,
    ) -> Result<super::super::input_notices::NoticeOrigin, String> {
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        let event = events.iter().find(|event| {
            let bound = match &event.record {
                BindingRecord::Bound { new: BindingTarget::Source(bound), .. } => bound == source,
                BindingRecord::Bound { new: BindingTarget::Pending { .. }, .. } => events.iter().any(|resolved| {
                    resolved.channel_id == self.channel && resolved.provider == self.provider
                        && matches!(&resolved.record, BindingRecord::Resolved { resolves_seq, source: bound }
                            if *resolves_seq == event.seq && bound == source)
                }),
                _ => false,
            };
            bound && event.channel_id == self.channel && event.provider == self.provider
                && event.seq != 0 && !event.tmux_session.trim().is_empty()
                && !event.execution_nonce.trim().is_empty()
                && target.is_none_or(|target| target["owner"] == event.tmux_session
                    && target["execution_nonce"] == event.execution_nonce)
        }).ok_or("native ticket binding is missing")?;
        Ok(super::super::input_notices::NoticeOrigin {
            record: crate::services::tui_o::shadow::SourceRange {
                source: source.clone(),
                start: record.start,
                end: record.end,
            },
            logical_session: event.tmux_session.clone(),
            binding_seq: event.seq,
            execution_nonce: event.execution_nonce.clone(),
        })
    }

    #[cfg(unix)]
    fn native_idle(&self, source: &SourceId) -> bool {
        // The typed port rechecks the latest binding; Current is a resume-time history hint.
        self.native
            .as_ref()
            .and_then(|native| native.seeds.get(source))
            .is_some_and(|seed| {
                seed.projection().is_ok_and(|seed| {
                    seed.idle_for_settlement()
                        && self
                            .complete_native_capture(source, seed.through())
                            .is_some()
                })
            })
    }

    /// The buffered unterminated tail, once the seed has every complete record before it.
    #[cfg(unix)]
    pub fn raw_tail(
        &self,
        source: &SourceId,
    ) -> Option<super::super::input_facts::native::terminal::Tail> {
        let reader = self.readers.iter().find(|r| &r.source == source)?;
        let capture = reader
            .capture
            .as_ref()
            .filter(|_| reader.pending.is_none())?;
        let seed = self.native.as_ref()?.seeds.get(source)?.projection().ok()?;
        let fingerprint = capture.fingerprint().ok()?;
        let buffered = !capture.tail().is_empty() && fingerprint.len == capture.read_through();
        (buffered && seed.through() == capture.captured_through()).then(|| {
            super::super::input_facts::native::terminal::Tail {
                through: seed.through(),
                prefix_hash: capture.prefix_hash(),
                digest: blake3::hash(capture.tail()).to_hex().to_string(),
                fingerprint,
            }
        })
    }

    #[cfg(unix)]
    pub(crate) fn reuse_raw_witness<'a>(
        &self,
        source: &SourceId,
        raw: &'a super::super::input_facts::native::terminal::RawWitness,
    ) -> Option<&'a super::super::input_facts::native::terminal::RawWitness> {
        (self.raw_tail(source).as_ref() == Some(&raw.tail)).then_some(raw)
    }

    /// Asks the port to prove a whole strict closer at EOF for one exact receipted ticket, then
    /// re-reads the registrations with that closer applied as a terminal-only edge.
    #[cfg(unix)]
    async fn raw_closer(
        &mut self,
        port: &super::super::actor::native_input::NativePort,
        source: &SourceId,
        record: &CapturedRecord,
        observed: &super::super::input_facts::native::Observation,
    ) -> Option<(
        super::super::input_facts::native::Observation,
        super::super::input_facts::native::terminal::RawWitness,
    )> {
        use super::super::input_facts::native::terminal;
        let tail = self.raw_tail(source)?;
        let reader = self.readers.iter().find(|r| &r.source == source)?;
        terminal::raw_closer(&observed.binding, reader.capture.as_ref()?.tail()).ok()?;
        let native = self.native.as_ref()?;
        let origin = self.native_origin(source, record, None).ok()?;
        let snapshot = port.inner.snapshot(origin).await.ok()?;
        for ticket in snapshot.registrations {
            let ticket = super::super::input_facts::native::with_devices(ticket, &observed.devices);
            let receipted = ticket.candidate && !ticket.receipts.is_empty();
            let Some(held) = ticket.ticket.source.clone().filter(|_| receipted) else {
                continue;
            };
            if !ticket.matches(&observed.binding) {
                continue;
            }
            let Ok(origin) = self.native_origin(source, record, Some(&held.target)) else {
                continue;
            };
            let mut offered = observed.clone();
            offered.binding_seq = origin.binding_seq;
            let proof = port
                .inner
                .terminal(offered, ticket, tail.clone(), origin.clone());
            let raw = match proof.await {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::debug!(channel=self.channel, %error, "native terminal proof held");
                    continue;
                }
            };
            let snapshot = port.inner.snapshot(origin.clone()).await.ok()?;
            let closed = native.observe(
                (self.channel, &observed.devices),
                source,
                &origin,
                snapshot,
                Some(&raw),
                || self.classifier_owner(source, record),
            );
            return closed.ok().map(|(closed, _)| (closed, raw));
        }
        None
    }

    /// An unread or partial tail can become terminal evidence without advancing the seed.
    #[cfg(unix)]
    fn complete_native_capture(&self, source: &SourceId, through: u64) -> Option<Fingerprint> {
        let reader = self.readers.iter().find(|r| &r.source == source)?;
        if reader.pending.is_some() {
            return None;
        }
        let fingerprint = match &reader.capture {
            Some(capture)
                if through == capture.captured_through() && through == capture.read_through() =>
            {
                capture.fingerprint().ok()?
            }
            None if matches!(
                reader.retired_watch,
                Some(RetiredWatch::Path | RetiredWatch::PathUntil(_))
            ) =>
            {
                Fingerprint::path(source).ok()?
            }
            _ => return None,
        };
        (through == fingerprint.len).then_some(fingerprint)
    }

    #[cfg(unix)]
    pub async fn offer_native(&mut self, port: &super::super::actor::native_input::NativePort) {
        let channel = self.channel;
        port.inner.retry().await;
        let sources: Vec<_> = self
            .readers
            .iter()
            .filter(|r| !self.suspension.contains(&r.source))
            .map(|r| r.source.clone())
            .collect();
        for source in sources {
            let devices = self.rotation.devices(&source).to_vec();
            let scope = (self.channel, devices.as_slice());
            let Some(native) = &mut self.native else {
                return;
            };
            native.revision = native.revision.saturating_add(1);
            let projection = native.seeds.get(&source).map(|seed| {
                (seed.projection()).inspect_err(|e| held(channel, (None, 0), "projection", e))
            });
            let through = match projection {
                Some(Ok(seed)) => seed.through(),
                _ => continue,
            };
            let record = CapturedRecord {
                start: 0,
                end: through,
                line: Vec::new(),
            };
            let binding_tail = *self.notice.borrow();
            let capture = self.complete_native_capture(&source, through);
            let quiet = self
                .native
                .as_ref()
                .and_then(|native| native.seeds.get(&source))
                .and_then(|seed| seed.quiet.as_ref())
                .filter(|quiet| {
                    quiet.origin.record.end == through
                        && quiet.binding_tail == binding_tail
                        && capture.as_ref() == Some(&quiet.capture)
                        && quiet.devices == devices
                });
            let (origin, known) = match quiet {
                Some(quiet) => (
                    quiet.origin.clone(),
                    Some(quiet.registry_revisions.as_slice()),
                ),
                None => {
                    let Ok(origin) = self
                        .native_origin(&source, &record, None)
                        .inspect_err(|e| held(channel, (None, 0), "origin", e))
                    else {
                        continue;
                    };
                    (origin, None)
                }
            };
            let mut snapshot = match port.inner.snapshot_since(origin.clone(), known).await {
                Ok(Some(snapshot)) => snapshot,
                // An unchanged snapshot does not advance the anchors' view, so its pieces can go stale.
                Ok(None) => continue,
                Err(error) => {
                    held(channel, (None, origin.binding_seq), "snapshot", &error);
                    if let Some(seed) = self
                        .native
                        .as_mut()
                        .and_then(|native| native.seeds.get_mut(&source))
                    {
                        seed.quiet = None;
                    }
                    continue;
                }
            };
            let receipt_decision = snapshot.receipt_decision.take();
            let registry_revisions = snapshot.registry_revisions.clone();
            let has_open_barrier = snapshot.has_open_barrier;
            let Some(native) = self.native.as_ref() else {
                continue;
            };
            let mut kept = (snapshot.registrations.clone(), registry_revisions.clone());
            let Ok((mut observed, mut barriers)) = native
                .observe(scope, &source, &origin, snapshot, None, || {
                    self.classifier_owner(&source, &record)
                })
                .inspect_err(|e| held_pending(channel, &kept.0, "observe", e))
            else {
                continue;
            };
            if !has_open_barrier
                && observed.receipts.is_empty()
                && observed.evidence.is_empty()
                && barriers.is_empty()
                && let Some(capture) = capture
                && binding_tail != u64::MAX
            {
                native.settle_anchors(scope, &source, (kept.0, &kept.1));
                let Some(seed) = self
                    .native
                    .as_mut()
                    .and_then(|native| native.seeds.get_mut(&source))
                else {
                    continue;
                };
                seed.quiet = Some(QuietOffer {
                    origin,
                    binding_tail,
                    capture,
                    devices,
                    registry_revisions,
                });
                continue;
            }
            let Some(native) = self.native.as_ref() else {
                continue;
            };
            if let Some(receipt) = observed.receipts.first() {
                let ticket = &receipt.identity().1.clone();
                let note = |seq, step: &'static str| {
                    move |e: &String| held(channel, (Some(ticket), seq), step, e)
                };
                let Some(source_ticket) = &ticket.source else {
                    continue;
                };
                let Ok(origin) = self
                    .native_origin(&source, &record, Some(&source_ticket.target))
                    .inspect_err(note(0, "receipt_origin"))
                else {
                    continue;
                };
                let seq = origin.binding_seq;
                observed.binding_seq = seq;
                if receipt_decision.is_some_and(|decision| decision.holds(&observed, &origin)) {
                    continue;
                }
                let Ok((current, _)) = port
                    .inner
                    .snapshot(origin.clone())
                    .await
                    .inspect_err(note(seq, "receipt_snapshot"))
                    .and_then(|snapshot| {
                        (native.observe(scope, &source, &origin, snapshot, None, || {
                            self.classifier_owner(&source, &record)
                        }))
                        .inspect_err(note(seq, "receipt_observe"))
                    })
                else {
                    continue;
                };
                if let Err(error) = port.inner.receipt(observed, current, origin.clone()).await {
                    note(seq, "receipt_submit")(&error);
                    continue;
                }
                // The Event changed the fingerprint and self/foreign classification together.
                let snapshot = port.inner.snapshot(origin.clone()).await;
                let Ok(snapshot) = snapshot.inspect_err(note(seq, "recheck_snapshot")) else {
                    continue;
                };
                kept = (
                    snapshot.registrations.clone(),
                    snapshot.registry_revisions.clone(),
                );
                let fresh = native.observe(scope, &source, &origin, snapshot, None, || {
                    self.classifier_owner(&source, &record)
                });
                let Ok(fresh) = fresh.inspect_err(note(seq, "recheck_observe")) else {
                    continue;
                };
                (observed, barriers) = fresh;
                if !observed.receipts.is_empty() {
                    if observed.receipts[0].identity().1 == ticket {
                        note(seq, "receipt_still_pending")(&"recorded receipt unseen".into());
                    }
                    continue;
                }
            }
            native.settle_anchors(scope, &source, (kept.0, &kept.1));
            for proof in &barriers {
                let Some(target) = proof.ticket.source.as_ref().map(|s| &s.target) else {
                    continue;
                };
                let Ok(origin) = self.native_origin(&source, &record, Some(target)) else {
                    continue;
                };
                let Ok(snapshot) = port.inner.snapshot(origin.clone()).await else {
                    continue;
                };
                let Ok((mut current, mut current_barriers)) =
                    native.observe(scope, &source, &origin, snapshot, None, || {
                        self.classifier_owner(&source, &record)
                    })
                else {
                    continue;
                };
                let mut offered = observed.clone();
                offered.binding_seq = origin.binding_seq;
                offered.evidence.clear();
                current.evidence.clear();
                current_barriers
                    .retain(|p| p.namespace == proof.namespace && p.ticket.key == proof.ticket.key);
                if let Err(error) = port
                    .inner
                    .abstain(
                        offered,
                        current,
                        (vec![proof.clone()], current_barriers),
                        false,
                        origin,
                    )
                    .await
                {
                    tracing::debug!(channel=self.channel, %error, "native barrier held");
                }
            }
            let raw = self.raw_closer(port, &source, &record, &observed).await;
            if let Some((closed, _)) = &raw {
                observed = closed.clone();
            }
            let Some(native) = self.native.as_ref() else {
                continue;
            };
            for index in 0..observed.evidence.len() {
                let Some(target) = observed.evidence[index]
                    .ticket
                    .source
                    .as_ref()
                    .map(|s| &s.target)
                else {
                    continue;
                };
                let Ok(origin) = self.native_origin(&source, &record, Some(target)) else {
                    continue;
                };
                let mut offered = observed.clone();
                offered.binding_seq = origin.binding_seq;
                let Ok(snapshot) = port.inner.snapshot(origin.clone()).await else {
                    break;
                };
                // A proof holds only while the capture still shows the tail it was read from.
                let raw = raw
                    .as_ref()
                    .and_then(|(_, raw)| self.reuse_raw_witness(&source, raw));
                let Ok((current, _)) =
                    native.observe(scope, &source, &origin, snapshot, raw, || {
                        self.classifier_owner(&source, &record)
                    })
                else {
                    break;
                };
                if let Err(error) = port
                    .inner
                    .offer(offered, current, index, origin.clone())
                    .await
                {
                    tracing::debug!(channel=self.channel, %error, "native input offer held");
                }
            }
            if self.native_idle(&source) {
                let Ok(events) = self.bindings.binding_events_since(self.channel, 0) else {
                    continue;
                };
                let Some(binding) = events.iter().rev().find(|e| {
                    e.channel_id == self.channel
                        && e.provider == self.provider
                        && matches!(e.record, BindingRecord::Bound { .. })
                }) else {
                    continue;
                };
                let target = serde_json::json!({"owner":binding.tmux_session,"execution_nonce":binding.execution_nonce});
                let Ok(origin) = self.native_origin(&source, &record, Some(&target)) else {
                    continue;
                };
                let Ok(snapshot) = port.inner.snapshot(origin.clone()).await else {
                    continue;
                };
                let Some(native) = &self.native else {
                    continue;
                };
                let Ok((mut current, _)) =
                    native.observe(scope, &source, &origin, snapshot, None, || {
                        self.classifier_owner(&source, &record)
                    })
                else {
                    continue;
                };
                current.evidence.clear();
                if let Err(error) = port
                    .inner
                    .abstain(
                        current.clone(),
                        current,
                        (Vec::new(), Vec::new()),
                        self.native_idle(&source),
                        origin,
                    )
                    .await
                {
                    tracing::debug!(channel=self.channel, %error, "native Idle handoff held");
                }
            }
        }
    }
}
