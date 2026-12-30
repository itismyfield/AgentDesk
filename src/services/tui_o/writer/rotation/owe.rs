#[cfg(unix)]
use super::super::binding::{NativeBindings, OfferLog};
use std::collections::VecDeque;

use super::{
    BindingEvent, BindingEvents, BindingRecord, Boundary, CaptureBatch, CleanupWitness, Derived,
    Fingerprint, Instant, RetiredWatch, SourceCapture, Sources, SystemTime, UnitDeriver,
    claude_boundary,
    fork_lineage::{Class, RowIds},
};
use crate::services::tui_o::shadow::{CapturedRecord, SourceId, SourceRange, UnitKey};
use crate::services::tui_o::store::rotation::SourceLink;
use crate::services::tui_o::store::spool::source_key;

#[cfg(unix)]
mod deferred;
#[cfg(unix)]
mod observe_memo;
#[cfg(unix)]
mod terminal_capture;
#[cfg(unix)]
use super::super::actor::native_input::ReceiptReply;
#[cfg(unix)]
use super::super::input_facts::native::receipt_note::{held, held_pending, unbound};
use super::super::input_notices::NoticeOrigin;
#[cfg(unix)]
struct OriginMemo {
    tail: u64,
    index: std::sync::Arc<NativeBindings>,
}

#[cfg(unix)]
enum Lookup<'a> {
    First,
    Ticket(&'a crate::domain::human_input::native_source::SourceTarget),
    Latest,
}

#[cfg(unix)]
impl Lookup<'_> {
    fn event<'a>(self, index: &'a NativeBindings, source: &SourceId) -> Option<&'a BindingEvent> {
        match self {
            Self::First => index.for_source(source, None),
            Self::Ticket(target) => index.for_execution(
                source,
                target["owner"].as_str()?,
                target["execution_nonce"].as_str()?,
            ),
            Self::Latest => {
                let latest = index.latest_bound()?;
                index.for_execution(source, &latest.tmux_session, &latest.execution_nonce)
            }
        }
    }
}

fn origin_record(source: &SourceId, record: &CapturedRecord, event: &BindingEvent) -> NoticeOrigin {
    NoticeOrigin {
        record: SourceRange {
            source: source.clone(),
            start: record.start,
            end: record.end,
        },
        logical_session: event.tmux_session.clone(),
        binding_seq: event.seq,
        execution_nonce: event.execution_nonce.clone(),
    }
}

fn streamed(channel: u64, source: &SourceId, record: &CapturedRecord) -> bool {
    use crate::services::session_host::terminal_choice::streamed;
    streamed(channel, &source.session_id, &source.path, record.start)
}

fn excluded(
    (channel_id, provider): (u64, super::ShadowProvider),
    record: &CapturedRecord,
) -> Vec<Derived> {
    let value: Option<serde_json::Value> = serde_json::from_slice(&record.line).ok();
    let keys = value.and_then(|value| super::record_keys(provider, &value));
    let keys = keys.into_iter().flatten();
    let excluded = keys.map(|(native_key, kind, _)| Derived::Excluded {
        unit_key: UnitKey {
            channel_id,
            provider,
            native_key,
            kind,
        },
        reason: "stream_range".into(),
    });
    excluded.collect()
}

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
        let context = (identity_version, None);
        self.owe_frame(deriver, owed, (source, &key), record, context);
    }

    pub(in crate::services::tui_o::writer) fn owe_tail(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        source: (&SourceId, &str),
        tail: &CapturedRecord,
        (context, origin): ((u32, Option<&[BindingEvent]>), Option<NoticeOrigin>),
    ) {
        if deriver
            .restart_projection()
            .should_derive_tail(source.1, tail)
        {
            self.owe_with_binding_log(deriver, owed, source, tail, context, origin);
        }
    }

    pub(super) fn owe_with_binding_log(
        &mut self,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        (source, key): (&SourceId, &str),
        record: &CapturedRecord,
        (identity_version, bindings): (u32, Option<&[BindingEvent]>),
        physical: Option<NoticeOrigin>,
    ) {
        let streamed = streamed(self.channel, source, record);
        let mut derive = || {
            if streamed {
                return excluded((self.channel, self.provider), record);
            }
            let notice_origin = || {
                if let Some(origin) = physical.clone() {
                    return Ok(origin);
                }
                match bindings {
                    Some(events) => self.notice_origin_from(source, record, events),
                    None => self.notice_origin(source, record),
                }
            };
            let prompt_execution =
                |value: &serde_json::Value| self.prompt_execution(source, record, bindings, value);
            deriver.derive_owed(
                (source, key),
                record,
                identity_version,
                notice_origin,
                prompt_execution,
            )
        };
        let Some(link) = self.rotation.links.get(key) else {
            return owed.owe(source, record, derive());
        };
        match link.boundary {
            Boundary::Pending { .. } => {}
            Boundary::Undecided if streamed => {}
            Boundary::Owed { .. } => {
                if link.boundary.owes(record.start) {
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

    fn prompt_execution(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
        bindings: Option<&[BindingEvent]>,
        value: &serde_json::Value,
    ) -> Option<String> {
        use crate::services::agent_protocol::claude_record::ClaudeRecord;
        let at: chrono::DateTime<chrono::Utc> = value["timestamp"].as_str()?.parse().ok()?;
        let row = ClaudeRecord::new(value);
        if source.session_id.is_empty()
            || row.session_id()? != source.session_id.as_str()
            || !row.human_prompt()
        {
            return None;
        }
        let history;
        let events = match bindings {
            Some(events) => events,
            None => {
                history = self.bindings.binding_events_since(self.channel, 0).ok()?;
                &history
            }
        };
        if events.iter().enumerate().any(|(i, event)| {
            event.seq != i as u64 + 1
                || event.channel_id != self.channel
                || event.provider != self.provider
        }) {
            return None;
        }
        let origin = self.notice_origin_from(source, record, events).ok()?;
        let event = events.iter().rev().find(|event| {
            matches!(event.record, BindingRecord::Bound { .. }) && event.committed_at <= at
        })?;
        if event.seq < origin.binding_seq
            || event.tmux_session != origin.logical_session
            || event.execution_nonce.trim().is_empty()
        {
            return None;
        }
        let (bound, resolved) = event.resolved_source(events).ok()??;
        if bound != source
            || events.iter().any(|later| {
                event.seq < later.seq
                    && later.seq < resolved
                    && later.tmux_session == event.tmux_session
                    && !matches!(later.record, BindingRecord::Rejected { .. })
            })
        {
            return None;
        }
        if let BindingRecord::Bound {
            new:
                super::BindingTarget::Pending {
                    payload_session_id,
                    payload_transcript_path,
                },
            ..
        } = &event.record
            && (payload_session_id != &source.session_id
                || (!payload_transcript_path.as_os_str().is_empty()
                    && *payload_transcript_path != source.path))
        {
            return None;
        }
        Some(event.execution_nonce.clone())
    }

    pub(crate) fn notice_origin(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
    ) -> Result<NoticeOrigin, String> {
        let events = self.bindings.binding_events_since(self.channel, 0)?;
        self.notice_origin_from(source, record, &events)
    }

    fn notice_origin_from(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
        events: &[BindingEvent],
    ) -> Result<NoticeOrigin, String> {
        let refreshed = events.iter().any(|event| {
            self.checkpoint.is_some_and(|seq| event.seq <= seq)
                && event.source_refresh().is_some_and(|(_, new)| new == source)
        });
        let attached = |bound: &SourceId| {
            bound == source
                || (refreshed && crate::services::tui_o::shadow::capture::same_file(bound, source))
        };
        let matches_source = |event: &BindingEvent| {
            matches!(event.record, BindingRecord::Bound { .. })
                && event.bound_targets(events).any(attached)
        };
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
        Ok(origin_record(source, record, event))
    }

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
        let Some(from) = claude_boundary::parent_from(&self.rotation, parent) else {
            return Ok(false);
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
    pub(super) capture: Option<SourceCapture>,
    pub(super) verified_child: Option<crate::services::tui_o::shadow::capture::VerifiedPrefix>,
    pub(super) pending: Option<CaptureBatch>,
    pub(super) captured_any: bool,
    pub(super) quiet: Option<(u64, Instant)>,
    pub(super) rotated_at: Option<Instant>,
    pub(super) growth_alarmed: bool,
    pub(super) retired_watch: Option<RetiredWatch>,
    pub(super) drain_to: Option<u64>,
    pub(super) dormant: Option<Instant>,
    pub(super) idle: Option<(Fingerprint, Instant)>,
    pub(super) observation: Option<CleanupWitness>,
    pub(super) persisted_at: Option<SystemTime>,
    pub(super) parked: bool,
    pub(super) age: Option<super::reader_count::AgeObservation>,
}
impl Reader {
    #[cfg(unix)]
    fn complete_native_capture(&self, through: u64) -> Option<Fingerprint> {
        if self.pending.is_some() {
            return None;
        }
        let fingerprint = match &self.capture {
            Some(capture)
                if through == capture.captured_through() && through == capture.read_through() =>
            {
                capture.fingerprint().ok()?
            }
            None if matches!(
                self.retired_watch,
                Some(RetiredWatch::Path | RetiredWatch::PathUntil(_))
            ) =>
            {
                Fingerprint::path(&self.source).ok()?
            }
            _ => return None,
        };
        (through == fingerprint.len).then_some(fingerprint)
    }

    pub(super) fn new(source: SourceId, capture: Option<SourceCapture>) -> Self {
        Self {
            key: source_key(&source),
            source,
            capture,
            pending: None,
            verified_child: None,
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

    pub(super) fn quiescent(&self) -> bool {
        self.pending.is_none()
            && self.drain_to.is_none()
            && self
                .capture
                .as_ref()
                .is_none_or(|capture| capture.read_through() == capture.captured_through())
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
    binding_tail: u64,
    binding_version: Option<u64>,
    capture: Fingerprint,
    devices: Vec<u64>,
    registry_revisions: Vec<u64>,
}

#[cfg(unix)]
#[derive(Default)]
struct RetrySources {
    revisions: Option<Vec<u64>>,
    pending: Vec<usize>,
}

#[cfg(unix)]
impl RetrySources {
    fn quiet(&mut self, revisions: &[u64]) {
        if self
            .revisions
            .get_or_insert_with(|| revisions.to_vec())
            .as_slice()
            == revisions
        {
            self.pending.pop();
        }
    }
}

#[derive(Default)]
pub(super) struct NativeSources {
    #[cfg(unix)]
    seeds: std::collections::HashMap<SourceId, observe_memo::Seed>,
    #[cfg(unix)]
    deferred: std::collections::HashMap<SourceId, super::Cursor>,
    #[cfg(unix)]
    revision: u64,
    incomplete: bool,
    unsettled: std::collections::HashSet<SourceId>,
    #[cfg(unix)]
    retry: RetrySources,
    #[cfg(unix)]
    source_revision: u64,
    failed_openers: Vec<(SourceId, u64)>,
    anchors: super::super::reply_anchor::Anchors,
    gauge: crate::services::process_boot::Gauge<
        { crate::services::process_boot::cache::NATIVE_SOURCES },
    >,
}

#[cfg(unix)]
fn failed_openers(ends: &[(SourceId, u64)], source: &SourceId) -> Vec<u64> {
    let same = crate::services::tui_o::shadow::capture::same_file;
    ends.iter()
        .filter(|(ended, _)| same(ended, source))
        .map(|(_, opener)| *opener)
        .collect()
}

pub(super) fn open_native(
    native: &mut Option<NativeSources>,
    channel: u64,
    provider: crate::services::tui_o::shadow::ShadowProvider,
    cursor: &crate::services::tui_o::store::spool::Cursor,
) -> std::io::Result<SourceCapture> {
    #[cfg(unix)]
    if let Some(native) = native {
        let (capture, seed) = native.prepare(channel, provider, cursor)()?;
        native.install(&cursor.source, seed);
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
    open_native(native, channel, provider, cursor).map_err(open_error)
}

fn open_error(error: std::io::Error) -> super::Reopen {
    match error.kind() {
        std::io::ErrorKind::InvalidData => super::Reopen::Changed,
        _ => super::Reopen::Unread(error),
    }
}

impl NativeSources {
    pub(super) fn in_progress(&self) -> bool {
        self.incomplete || !self.unsettled.is_empty()
    }

    pub(super) fn settled(&self, source: &SourceId) -> bool {
        !self.incomplete && !self.unsettled.contains(source)
    }

    pub(super) fn end(&mut self, source: &SourceId) {
        #[cfg(unix)]
        if self.seeds.remove(source).is_some() || self.deferred.remove(source).is_some() {
            self.source_revision = self.source_revision.wrapping_add(1);
        }
        #[cfg(not(unix))]
        let _ = source;
        self.measure();
    }

    pub(super) fn measure(&self) {
        let (mut entries, mut bytes) = self.anchors.size();
        #[cfg(unix)]
        {
            entries += self.deferred.len();
            bytes += self.deferred.len() * size_of::<(SourceId, super::Cursor)>();
        }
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
    fn settle_anchors(
        &self,
        (channel, devices): (u64, &[u64]),
        source: &SourceId,
        (registrations, revisions): (
            impl AsRef<[super::super::input_facts::native::Registration]>,
            &[u64],
        ),
    ) -> bool {
        self.measure();
        let Some(seed) = self.seeds.get(source) else {
            return false;
        };
        let Ok(projection) = seed.projection() else {
            return false;
        };
        let generation = (revisions, channel, devices);
        let used = observe_memo::Use::Anchored;
        let Ok(stamp) = seed.stamp_prepared(used, generation, || {
            registrations
                .as_ref()
                .iter()
                .filter(|r| r.ticket.channel_id == channel && !r.not_sent)
                .cloned()
                .map(|r| super::super::input_facts::native::with_devices(r, devices))
                .collect()
        }) else {
            return false;
        };
        let key = (
            projection.through(),
            format!("{}:{devices:?}", stamp.fingerprint),
        );
        self.anchors
            .settle(source, key, || projection.memberships(&stamp.registrations))
    }

    fn append(&mut self, source: &SourceId, record: &CapturedRecord) {
        if let Some(seed) = self.seeds.get_mut(source) {
            seed.append(record);
            self.source_revision = self.source_revision.wrapping_add(1);
        }
    }

    async fn observe(
        &self,
        (channel, devices): (u64, &[u64]),
        source: &SourceId,
        origin: &NoticeOrigin,
        snapshot: &super::super::actor::native_input::Snapshot,
        raw: Option<&super::super::input_facts::native::terminal::RawWitness>,
        current: impl FnOnce(&[u64]) -> bool,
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
            provider: projection.provider(),
            source: source.clone(),
        };
        let generation = (snapshot.registry_revisions.as_slice(), channel, devices);
        let stamp = seed.stamp_prepared(observe_memo::Use::Observed, generation, || {
            unbound(&binding, &snapshot.registrations, devices);
            snapshot
                .registrations
                .iter()
                .filter(|r| r.ticket.channel_id == channel)
                .cloned()
                .map(|r| super::super::input_facts::native::with_devices(r, devices))
                .filter(|r| r.ticket.source.is_none() || r.matches(&binding))
                .collect()
        })?;
        let (evidence, running, barriers, receipts) = seed
            .analyzed(source, stamp.registrations, stamp.spelled, raw, || {
                current(&snapshot.registry_revisions)
            })
            .await?;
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
                running,
                receipts,
            },
            barriers,
        ))
    }
}

impl<B: BindingEvents> Sources<B> {
    pub(crate) fn reply_anchors(&self) -> Option<super::super::reply_anchor::Anchors> {
        self.native.as_ref().map(|native| native.anchors.clone())
    }

    pub fn with_native_inputs(mut self, enabled: bool) -> Self {
        if enabled {
            self.native = Some(NativeSources::default());
        }
        self
    }

    pub(in crate::services::tui_o::writer) fn install_failures(
        &mut self,
        openers: Vec<(SourceId, u64)>,
    ) {
        let Some(native) = (self.native.as_mut()).filter(|native| native.failed_openers != openers)
        else {
            return;
        };
        native.failed_openers = openers;
        #[cfg(unix)]
        {
            let mut closed = false;
            for (source, seed) in &mut native.seeds {
                closed |= seed.install_failures(failed_openers(&native.failed_openers, source));
            }
            native.source_revision = native.source_revision.wrapping_add(u64::from(closed));
        }
    }

    pub(super) async fn reopen_native(
        &mut self,
        cursor: &super::Cursor,
    ) -> Result<SourceCapture, super::Reopen> {
        let failed = |error| super::Reopen::Unread(std::io::Error::other(error));
        #[cfg(unix)]
        if let Some(native) = &mut self.native {
            let load = native.prepare(self.channel, self.provider, cursor);
            let (capture, seed) = tokio::task::spawn_blocking(load)
                .await
                .map_err(failed)?
                .map_err(open_error)?;
            native.install(&cursor.source, seed);
            return Ok(capture);
        }
        let cursor = cursor.clone();
        tokio::task::spawn_blocking(move || super::reopen(&cursor))
            .await
            .map_err(failed)?
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn native_reductions(&self) -> usize {
        let seeds = self.native.iter().flat_map(|native| native.seeds.values());
        seeds.map(observe_memo::Seed::reduced).sum()
    }

    #[cfg(unix)]
    fn native_seed(&self, source: &SourceId) -> Option<&observe_memo::Seed> {
        self.native.as_ref()?.seeds.get(source)
    }

    #[cfg(unix)]
    pub(super) fn owes_ticketless(&self, source: &SourceId) -> bool {
        self.native_seed(source).is_some_and(|seed| {
            !(seed.saved.try_lock()).is_ok_and(|saved| seed.closed_through() <= *saved)
        })
    }

    #[cfg(unix)]
    fn native_tail(&self) -> u64 {
        self.notice
            .has_changed()
            .map_or(u64::MAX, |_| *self.notice.borrow())
    }

    #[cfg(unix)]
    fn native_origin(
        &self,
        log: &mut OfferLog,
        source: &SourceId,
        record: &CapturedRecord,
        lookup: Lookup<'_>,
    ) -> Result<NoticeOrigin, String> {
        let tail = self.native_tail();
        let project = |index: &NativeBindings| {
            lookup
                .event(index, source)
                .map(|event| origin_record(source, record, event))
                .ok_or_else(|| "native ticket binding is missing".to_string())
        };
        let Some(seed) = self.native_seed(source) else {
            return project(
                log.origins(self.channel, tail, self.bindings.as_ref())?
                    .as_ref(),
            );
        };
        let mut memo = seed.origins.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kept) = &*memo
            && kept.tail == tail
        {
            return project(&kept.index);
        }
        *memo = None;
        drop(memo);
        let index = log.origins(self.channel, tail, self.bindings.as_ref())?;
        let origin = project(&index)?;
        if index.version().is_none() && tail != u64::MAX && self.native_tail() == tail {
            *seed.origins.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(OriginMemo { tail, index });
        }
        Ok(origin)
    }

    #[cfg(unix)]
    fn native_idle(&self, source: &SourceId) -> Option<super::super::input_facts::native::Idle> {
        self.native_seed(source)
            .and_then(|seed| seed.projection().ok())
            .and_then(|seed| {
                self.readers
                    .iter()
                    .find(|r| &r.source == source)?
                    .complete_native_capture(seed.through())?;
                seed.idle_proof()
            })
    }

    #[cfg(unix)]
    pub fn native_state(&self) -> (u64, bool) {
        self.native
            .as_ref()
            .map_or((0, false), |n| (n.source_revision, n.in_progress()))
    }

    #[cfg(unix)]
    pub(in crate::services::tui_o::writer) fn unsettled_source(&self) -> Option<&SourceId> {
        self.native.as_ref()?.unsettled.iter().next()
    }

    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub async fn offer_native(&mut self, port: &super::super::actor::native_input::NativePort) {
        self.offer_native_since(port, None).await;
    }

    #[cfg(unix)]
    pub(in crate::services::tui_o::writer) async fn offer_native_since(
        &mut self,
        port: &super::super::actor::native_input::NativePort,
        retry: Option<(u64, u64)>,
    ) {
        let channel = self.channel;
        port.inner.retry().await;
        let mut log = OfferLog::default();
        let mut unsettled = std::collections::HashSet::new();
        let Some(native) = &mut self.native else {
            return;
        };
        let saved = std::mem::take(&mut native.retry);
        let mut subset = retry
            .zip(saved.revisions)
            .map(|(input, revisions)| (input, revisions, saved.pending.into_iter().peekable()));
        let mut next = RetrySources::default();
        let mut position = 0;
        let mut skipped = false;
        let mut complete = true;
        let source_revision = native.source_revision;
        let notice = self.notice.clone();
        let restart = crate::services::tui_o::store::restart_end::subscribe(channel);
        'sources: loop {
            if let Some(((work, binding), revisions, remaining)) = &mut subset
                && remaining.peek().copied() != Some(position)
                && (skipped || position < self.readers.len())
                && (self.native_state().0 != source_revision
                    || self.native_tail() != *binding
                    || *binding == u64::MAX
                    || port.inner.work_stamp() != std::task::Poll::Ready(Some(*work))
                    || port.inner.quiet_revisions().await.as_ref() != Some(revisions))
            {
                complete = position == 0;
                subset = None;
            }
            let index = if let Some((_, revisions, remaining)) = &mut subset {
                if next.revisions.is_none() {
                    next.revisions = Some(revisions.clone());
                }
                let Some(index) = remaining.next() else { break };
                skipped |= position < index;
                index
            } else {
                position
            };
            let Some(reader) = self.readers.get(index) else {
                break;
            };
            position = index + 1;
            next.pending.push(index);
            if self.suspension.contains(&reader.source) {
                continue;
            }
            let source = reader.source.clone();
            let launched = reader.captured_any;
            let devices = self
                .rotation
                .devices
                .get(&reader.key)
                .cloned()
                .unwrap_or_default();
            let scope = (self.channel, devices.as_slice());
            let Some(native) = &mut self.native else {
                return;
            };
            native.revision = native.revision.saturating_add(1);
            let Some((through, deferred)) = native.offer_prefix(channel, &source) else {
                continue;
            };
            let record = CapturedRecord {
                start: 0,
                end: through,
                line: Vec::new(),
            };
            let binding_tail = self.native_tail();
            let Ok(origin) = self
                .native_origin(&mut log, &source, &record, Lookup::First)
                .inspect_err(|e| {
                    use crate::services::session_host::thread_host::registration;
                    if launched || log.current().is_none() || registration(channel).is_none() {
                        held(channel, (None, 0), "origin", e);
                    }
                })
            else {
                if log.current().is_none() {
                    unsettled.insert(source);
                }
                continue;
            };
            let binding_version = log.current().and_then(NativeBindings::version);
            let mut capture = (!deferred)
                .then(|| self.readers[index].complete_native_capture(through))
                .flatten();
            let known = self
                .native_seed(&source)
                .and_then(|seed| seed.quiet.as_ref())
                .filter(|quiet| {
                    quiet.capture.len == through
                        && quiet.binding_tail == binding_tail
                        && quiet.binding_version == binding_version
                        && capture.as_ref() == Some(&quiet.capture)
                        && quiet.devices == devices
                        && self.native_tail() == binding_tail
                })
                .map(|quiet| quiet.registry_revisions.as_slice());
            let viewed = port.inner.snapshot_since(origin.clone(), known).await;
            let (mut kept, incomplete_capture) = match viewed {
                Ok(Some(snapshot)) => {
                    if deferred {
                        match self
                            .restore_deferred(&source, &devices, &snapshot, log.current())
                            .await
                        {
                            Ok(false) => {
                                if !snapshot.has_open_barrier
                                    && binding_tail != u64::MAX
                                    && self.native_tail() == binding_tail
                                {
                                    next.quiet(&snapshot.registry_revisions);
                                }
                                continue;
                            }
                            Err(error) => {
                                unsettled.insert(source.clone());
                                held(
                                    channel,
                                    (None, origin.binding_seq),
                                    "retired_reopen",
                                    &error,
                                );
                                continue;
                            }
                            Ok(true) => {
                                capture = self.readers[index].complete_native_capture(through)
                            }
                        }
                    }
                    (snapshot, capture.is_none())
                }
                Ok(None) => {
                    if let Some(revisions) = known
                        && capture
                            .as_ref()
                            .is_some_and(|fp| Fingerprint::path(&source).ok().as_ref() == Some(fp))
                    {
                        next.quiet(revisions);
                    }
                    continue;
                }
                Err(error) => {
                    unsettled.insert(source.clone());
                    held(channel, (None, origin.binding_seq), "snapshot", &error);
                    if let Some(seed) = self
                        .native
                        .as_mut()
                        .and_then(|native| native.seeds.get_mut(&source))
                    {
                        seed.invalidate_offer();
                    }
                    continue;
                }
            };
            let has_open_barrier = kept.has_open_barrier;
            let Some(native) = self.native.as_ref() else {
                continue;
            };
            let still_current = |revisions: &[u64]| {
                !restart.has_changed().unwrap_or(true)
                    && notice.has_changed().map_or(u64::MAX, |_| *notice.borrow()) == binding_tail
                    && match port.inner.work_stamp() {
                        std::task::Poll::Ready(Some(revision)) => revisions == [revision],
                        std::task::Poll::Ready(None) => true,
                        std::task::Poll::Pending => false,
                    }
            };
            let Ok((mut observed, mut barriers)) = native
                .observe(scope, &source, &origin, &kept, None, still_current)
                .await
                .inspect_err(|e| held_pending(channel, &kept.registrations, "observe", e))
            else {
                unsettled.insert(source.clone());
                continue;
            };
            port.inner.running(&observed);
            let settle = |snapshot: &super::super::actor::native_input::Snapshot| {
                let registrations = &snapshot.registrations;
                let generation = (registrations, snapshot.registry_revisions.as_slice());
                if !native.settle_anchors(scope, &source, generation) {
                    return None;
                }
                if registrations
                    .iter()
                    .any(|r| r.candidate && r.ticket.source.is_none())
                {
                    return Some(true);
                }
                let seed = native.seeds.get(&source)?;
                let runs = native.anchors.ticketless(&source);
                let done = port.inner.save_ticketless(&origin, runs, &seed.saved);
                if done && let Ok(mut saved) = seed.saved.try_lock() {
                    *saved = seed.closed_through();
                }
                Some(done)
            };
            if !has_open_barrier
                && observed.receipts.is_empty()
                && observed.evidence.is_empty()
                && barriers.is_empty()
                && let Some(capture) = capture
                && binding_tail != u64::MAX
                && self.native_tail() == binding_tail
            {
                let settled = settle(&kept);
                if settled == Some(false) {
                    unsettled.insert(source.clone());
                }
                let quiet = settled == Some(true);
                if quiet && Fingerprint::path(&source).ok().as_ref() == Some(&capture) {
                    next.quiet(&kept.registry_revisions);
                }
                let Some(seed) = self
                    .native
                    .as_mut()
                    .and_then(|native| native.seeds.get_mut(&source))
                else {
                    continue;
                };
                seed.quiet = quiet.then_some(QuietOffer {
                    binding_tail,
                    binding_version,
                    capture,
                    devices,
                    registry_revisions: kept.registry_revisions,
                });
                continue;
            }
            let mut index = 0;
            while let Some(receipt) = observed.receipts.get(index) {
                let ticket = receipt.identity().1;
                let note = |seq, step: &'static str| {
                    move |e: &String| held(channel, (Some(ticket), seq), step, e)
                };
                let Some(source_ticket) = &ticket.source else {
                    continue 'sources;
                };
                let Ok(origin) = self
                    .native_origin(
                        &mut log,
                        &source,
                        &record,
                        Lookup::Ticket(&source_ticket.target),
                    )
                    .inspect_err(note(0, "receipt_origin"))
                else {
                    continue 'sources;
                };
                let seq = origin.binding_seq;
                observed.binding_seq = seq;
                unsettled.insert(source.clone());
                let snapshot = port.inner.snapshot(origin.clone()).await;
                let Ok(snapshot) = snapshot.inspect_err(note(seq, "receipt_snapshot")) else {
                    continue 'sources;
                };
                let Ok((mut current, _)) = native
                    .observe(scope, &source, &origin, &snapshot, None, still_current)
                    .await
                    .inspect_err(note(seq, "receipt_observe"))
                else {
                    continue 'sources;
                };
                let mut offered = observed.clone();
                if current.receipts.get(index) != Some(receipt) {
                    note(seq, "receipt_submit")(&"native receipt observation superseded".into());
                    continue 'sources;
                }
                offered.receipts.swap(0, index);
                current.receipts.swap(0, index);
                match port.inner.receipt(offered, current, origin.clone()).await {
                    Ok(ReceiptReply::Recorded) => {}
                    Ok(ReceiptReply::Contested) => {
                        note(seq, "receipt_submit")(&"native receipt ownership unresolved".into());
                        index += 1;
                        continue;
                    }
                    Err(error) => {
                        note(seq, "receipt_submit")(&error);
                        continue 'sources;
                    }
                }
                let snapshot = port.inner.snapshot(origin.clone()).await;
                let Ok(snapshot) = snapshot.inspect_err(note(seq, "recheck_snapshot")) else {
                    continue 'sources;
                };
                kept = snapshot;
                let fresh = native
                    .observe(scope, &source, &origin, &kept, None, still_current)
                    .await;
                let Ok(fresh) = fresh.inspect_err(note(seq, "recheck_observe")) else {
                    continue 'sources;
                };
                let remaining = observed.receipts[..index]
                    .iter()
                    .chain(&observed.receipts[index + 1..]);
                if !fresh.0.receipts.iter().eq(remaining) {
                    if fresh.0.receipts.iter().any(|r| r.identity().1 == ticket) {
                        note(seq, "receipt_still_pending")(&"recorded receipt unseen".into());
                    }
                    continue 'sources;
                }
                (observed, barriers) = fresh;
                port.inner.running(&observed);
            }
            if settle(&kept) == Some(false)
                || !observed.evidence.is_empty()
                || !barriers.is_empty()
                || (has_open_barrier && self.native_idle(&source).is_some())
                || incomplete_capture
            {
                unsettled.insert(source.clone());
            }
            for proof in &barriers {
                let Some(target) = proof.ticket.source.as_ref().map(|s| &s.target) else {
                    continue;
                };
                let Ok(origin) =
                    self.native_origin(&mut log, &source, &record, Lookup::Ticket(target))
                else {
                    continue;
                };
                let Ok(snapshot) = port.inner.snapshot(origin.clone()).await else {
                    continue;
                };
                let Ok((mut current, mut current_barriers)) = native
                    .observe(scope, &source, &origin, &snapshot, None, still_current)
                    .await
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
                        None,
                        origin,
                    )
                    .await
                {
                    tracing::debug!(channel=self.channel, %error, "native barrier held");
                }
            }
            let raw = self
                .raw_closer(&mut log, port, &source, &record, &observed, still_current)
                .await;
            if let Some((closed, _)) = &raw {
                observed = closed.clone();
            }
            let Some(native) = self.native.as_ref() else {
                continue;
            };
            let mut offer_held = false;
            for index in 0..observed.evidence.len() {
                let Some(target) = observed.evidence[index]
                    .ticket
                    .source
                    .as_ref()
                    .map(|s| &s.target)
                else {
                    continue;
                };
                let Ok(origin) =
                    self.native_origin(&mut log, &source, &record, Lookup::Ticket(target))
                else {
                    offer_held = true;
                    continue;
                };
                let mut offered = observed.clone();
                offered.binding_seq = origin.binding_seq;
                let Ok(snapshot) = port.inner.snapshot(origin.clone()).await else {
                    offer_held = true;
                    break;
                };
                let raw = raw
                    .as_ref()
                    .and_then(|(_, raw)| self.reuse_raw_witness(&source, raw));
                let Ok((current, _)) = native
                    .observe(scope, &source, &origin, &snapshot, raw, still_current)
                    .await
                else {
                    offer_held = true;
                    break;
                };
                match port
                    .inner
                    .offer(offered, current, index, origin.clone())
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => offer_held = true,
                    Err(error) => {
                        offer_held = true;
                        tracing::debug!(channel=self.channel, %error, "native input offer held");
                    }
                }
            }
            if !offer_held
                && (kept.has_open_barrier || !barriers.is_empty())
                && let Some(idle) = self.native_idle(&source)
            {
                let Ok(origin) = self.native_origin(&mut log, &source, &record, Lookup::Latest)
                else {
                    continue;
                };
                let Ok(snapshot) = port.inner.snapshot(origin.clone()).await else {
                    continue;
                };
                let Some(native) = &self.native else {
                    continue;
                };
                let Ok((mut current, _)) = native
                    .observe(scope, &source, &origin, &snapshot, None, still_current)
                    .await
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
                        Some(idle),
                        origin,
                    )
                    .await
                {
                    tracing::debug!(channel=self.channel, %error, "native Idle handoff held");
                }
            }
        }
        if let Some(native) = &mut self.native {
            native.unsettled = unsettled;
            native.incomplete = !complete;
            if complete {
                native.retry = next;
            }
        }
    }
}
