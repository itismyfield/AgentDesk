use std::collections::{HashMap, HashSet};
use std::{
    sync::{Arc, mpsc},
    time::{Duration, SystemTime},
};

use chrono::{TimeDelta, Utc};
use tokio::sync::watch;
use tokio::time::Instant;

use super::binding::{BindingCause, BindingEvent, BindingEvents, BindingRecord, BindingTarget};
use super::deliver::ChannelWriter;
use super::past_bind;
use super::pieces::{Derived, UnitDeriver};
use super::renumbered::{self, Logged, Names, Reopen, reopen};
use super::{AlarmSink, DeliveryLease, DiscordPort, ReaderConfig, WriterAlarm};
use crate::services::claude_tui::hook_server::HookEventKind;
use crate::services::tui_o::shadow::SourceAnomalyKind;
use crate::services::tui_o::shadow::capture::{Fingerprint, SourceCapture, same_file};
use crate::services::tui_o::shadow::identity::{RecordFact, classify};
use crate::services::tui_o::shadow::{
    CaptureBatch, CaptureOutcome, MAX_READ_BYTES, ShadowProvider, SourceId, UnitKind,
};
use crate::services::tui_o::store::cleanup_witness::{CleanupWitness, WITNESS_REFRESH};
use crate::services::tui_o::store::rotation::{
    Boundary, RefinedLink, Rotation, SourceLink, Successor,
};
use crate::services::tui_o::store::spool::{Cursor, SpoolFrame, source_key};
use crate::services::tui_o::store::{ChannelStore, StoreError};

pub const RETIRE_QUIET: Duration = Duration::from_secs(10);
pub const OLD_GROWTH_ALARM: Duration = Duration::from_secs(600);
pub const RETIRED_WATCH: Duration = Duration::from_secs(24 * 60 * 60);
pub const HOSTED_UNPROVEN_SILENCE: Duration = Duration::from_secs(60 * 60);
pub const MAX_READERS: usize = 3;
const DORMANT_QUIET: Duration = Duration::from_secs(30);
const DORMANT_POLL: Duration = Duration::from_secs(60);
pub const LINEAGE_SCAN_CAP_BYTES: u64 = 256 << 20;
const PENDING_BIND_ALARM_SECS: i64 = 60;

#[path = "rotation/claude_boundary.rs"]
mod claude_boundary;
#[path = "rotation/clear_end.rs"]
mod clear_end;
#[cfg(unix)]
#[path = "rotation/codex_end.rs"]
mod codex_end;
mod current;
#[path = "fork_lineage.rs"]
mod fork_lineage;
mod idle_reader;
mod owe;
mod source_refresh;
use current::Current;
use idle_reader::RetiredWatch;
#[path = "rotation/reader_count.rs"]
pub(super) mod reader_count;
#[path = "rotation/readers.rs"]
mod readers;
mod replay_order;
mod scoped;
mod spool_retention;
pub(crate) mod transition;
pub(super) use super::binding::bound_source;
use fork_lineage::Lineage;
pub use owe::Owe;
use owe::Reader;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Seen {
    Sealed,
    Announced,
}

#[cfg(unix)]
struct DurableEnds {
    stamp: Fingerprint,
    records: Vec<crate::services::tui_o::store::codex_end::CodexEnd>,
    checked: CheckedSources,
}

#[cfg(unix)]
type CheckedSources = HashMap<
    SourceId,
    (
        crate::services::tui_o::shadow::capture::VerifiedPrefix,
        Option<String>,
    ),
>;

struct Validation {
    cursor: Cursor,
    fingerprint: Fingerprint,
    observed_at: SystemTime,
    result: mpsc::Receiver<std::io::Result<Fingerprint>>,
    #[cfg(any(test, feature = "test-support"))]
    ready: Arc<std::sync::atomic::AtomicBool>,
}

pub struct Sources<B> {
    pub(crate) replayed: super::ReplaySummary,
    native: Option<owe::NativeSources>,
    replay_projection: u8,
    channel: u64,
    provider: ShadowProvider,
    bindings: Arc<B>,
    notice: watch::Receiver<u64>,
    checkpoint: Option<u64>,
    current: Current,
    view_tail: u64,
    spool_expiry: Option<SystemTime>,
    rotation: Rotation,
    readers: Vec<Reader>,
    suspension: super::suspension::Suspension,
    lineage: HashMap<String, Lineage>,
    prefix_seen: HashSet<String>,
    refined: Vec<SourceId>,
    dirty: bool,
    raised: Vec<WriterAlarm>,
    readers_alarmed: bool,
    replacement_complete: bool,
    pending_alarmed: Option<u64>,
    log_alarmed: bool,
    names: Names,
    pub(super) refreshed: Vec<(SourceId, SourceId)>,
    clear_notice: watch::Receiver<u64>,
    clear_due: bool,
    codex_end_due: bool,
    #[cfg(unix)]
    codex_ends: Option<DurableEnds>,
    reader_config: Option<ReaderConfig>,
    producer_absent: bool,
    last_wall: Option<SystemTime>,
    validation: Option<Validation>,
    #[cfg(any(test, feature = "test-support"))]
    jobs_started: usize,
    #[cfg(any(test, feature = "test-support"))]
    pub owe_key_builds: usize,
    #[cfg(any(test, feature = "test-support"))]
    hold_validation: bool,
}

fn halted(context: &'static str) -> impl Fn(StoreError) -> WriterAlarm {
    move |error| WriterAlarm::Halted {
        detail: format!("{context}: {error:?}"),
    }
}

fn halt(detail: impl Into<String>) -> WriterAlarm {
    WriterAlarm::Halted {
        detail: detail.into(),
    }
}

fn record_keys(
    provider: ShadowProvider,
    value: &serde_json::Value,
) -> Option<Vec<(String, UnitKind, Seen)>> {
    let mut keys = Vec::new();
    for fact in classify(provider, value) {
        match fact {
            RecordFact::Unit(key, kind, _) => keys.push((key, kind, Seen::Sealed)),
            RecordFact::Announced(key, kind) => keys.push((key, kind, Seen::Announced)),
            RecordFact::Blocked(_) | RecordFact::UnplacedResumeChrome => return None,
            _ => {}
        }
    }
    Some(keys)
}

fn proving_session(event: &BindingEvent) -> Option<&str> {
    let BindingRecord::Bound {
        new,
        cause,
        evidence,
        ..
    } = &event.record
    else {
        return None;
    };
    if evidence.hook_event != HookEventKind::SessionStart.as_str() {
        return None;
    }
    let leaves = match event.provider {
        ShadowProvider::Claude => {
            matches!(
                cause,
                BindingCause::Clear | BindingCause::Resume | BindingCause::Fork
            )
        }
        ShadowProvider::Codex => *cause == BindingCause::Clear,
    };
    leaves.then(|| match new {
        BindingTarget::Source(source) => source.session_id.as_str(),
        BindingTarget::Pending {
            payload_session_id, ..
        } => payload_session_id.as_str(),
    })
}

pub fn binding_baseline(
    events: &[BindingEvent],
    attached: impl Fn(&SourceId) -> bool,
) -> Option<u64> {
    let bound = events
        .iter()
        .rev()
        .find(|e| bound_source(e).is_some_and(&attached));
    bound.map(|event| event.seq)
}

impl<B: BindingEvents> Sources<B> {
    pub fn new(channel: u64, provider: ShadowProvider, bindings: Arc<B>) -> Self {
        let notice = bindings.subscribe(channel);
        Self {
            native: None,
            replay_projection: 0,
            channel,
            provider,
            bindings,
            notice,
            checkpoint: None,
            current: Current::Unknown,
            view_tail: 0,
            spool_expiry: None,
            rotation: Rotation::default(),
            readers: Vec::new(),
            suspension: super::suspension::Suspension::default(),
            lineage: HashMap::new(),
            prefix_seen: HashSet::new(),
            refined: Vec::new(),
            dirty: false,
            raised: Vec::new(),
            readers_alarmed: false,
            replacement_complete: false,
            pending_alarmed: None,
            log_alarmed: false,
            names: Names::new(provider),
            refreshed: Vec::new(),
            clear_notice: crate::services::tui_o::store::clear_end::subscribe(channel),
            clear_due: false,
            codex_end_due: false,
            #[cfg(unix)]
            codex_ends: None,
            replayed: super::ReplaySummary::default(),
            reader_config: None,
            producer_absent: false,
            last_wall: None,
            validation: None,
            #[cfg(any(test, feature = "test-support"))]
            jobs_started: 0,
            #[cfg(any(test, feature = "test-support"))]
            owe_key_builds: 0,
            #[cfg(any(test, feature = "test-support"))]
            hold_validation: false,
        }
    }

    fn owe_key(&mut self, source: &SourceId) -> String {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.owe_key_builds += 1;
        }
        source_key(source)
    }

    #[must_use]
    pub fn with_producer_absent(mut self, absent: bool) -> Self {
        self.producer_absent = absent;
        self
    }

    pub(super) async fn observe_pending_producer(
        &mut self,
        observe: impl FnOnce() -> futures::future::BoxFuture<'static, bool>,
    ) {
        if self.retention_caught_up()
            && self.rotation.links.values().any(|link| {
                matches!(link.boundary, Boundary::Pending { .. })
                    && self.resume_selected(&link.source)
            })
        {
            self.producer_absent = observe().await;
        }
    }

    pub(super) fn torn_tail(&self, source: &SourceId, through: u64, len: u64) -> bool {
        self.readers
            .iter()
            .find(|reader| reader.source == *source && reader.pending.is_none())
            .and_then(|reader| reader.capture.as_ref())
            .is_some_and(|capture| {
                let tail = capture.tail();
                let prefix = match std::str::from_utf8(tail) {
                    Ok(_) => tail,
                    Err(error) if error.error_len().is_none() && error.valid_up_to() > 0 => {
                        &tail[..error.valid_up_to()]
                    }
                    Err(_) => return false,
                };
                capture.captured_through() == through
                    && capture.read_through() == len
                    && serde_json::from_slice::<serde::de::IgnoredAny>(prefix)
                        .is_err_and(|error| error.is_eof())
            })
    }

    pub fn is_parked(&self, source: &SourceId) -> bool {
        self.readers
            .iter()
            .any(|reader| reader.source == *source && reader.parked)
    }

    #[must_use]
    pub fn with_readers(mut self, config: ReaderConfig) -> Self {
        self.reader_config = Some(config);
        self
    }

    fn seed_rotation(
        &self,
        store: &ChannelStore,
        events: &[BindingEvent],
        checkpoint: u64,
        freeze_drain: bool,
    ) -> Result<Rotation, WriterAlarm> {
        super::historical_hops::validate(events, checkpoint, self.channel)?;
        let mut rotation = self.rotation.clone();
        let attached =
            |source: &SourceId| self.resume_selected(source) && store.cursor(source).is_some();
        for (key, (old, mut next)) in super::historical_hops::fold(events, checkpoint) {
            let stitch = rotation.successors.get(&key).is_none_or(|stored| {
                stored.seq.is_none() && stored.proof.is_none() && stored.source == next.source
            });
            if stitch && attached(old) && attached(&next.source) {
                if freeze_drain {
                    next.drain_to = std::fs::metadata(&old.path).ok().map(|m| m.len());
                }
                rotation.successors.insert(key, next);
            }
        }
        Ok(rotation)
    }

    fn seed_hops<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        events: &[BindingEvent],
        checkpoint: u64,
    ) -> Result<Option<u64>, WriterAlarm> {
        let mut rotation = self.seed_rotation(writer.store(), events, checkpoint, true)?;
        let through = (!rotation.successors.is_empty()).then_some(checkpoint);
        let Some(history) = self.read_replacements(writer, through) else {
            return Ok(None);
        };
        self.replacement_complete = history.project(&mut rotation, checkpoint);
        writer
            .store()
            .commit_binding(&rotation, checkpoint, None, None)
            .map_err(halted("binding checkpoint"))?;
        self.rotation = rotation;
        self.checkpoint = Some(checkpoint);
        self.dirty = false;
        Ok(Some(checkpoint))
    }

    pub(super) async fn follow_async<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        let checkpoint = match self.checkpoint {
            Some(checkpoint) => checkpoint,
            None => match self.seed(writer)? {
                Some(checkpoint) => checkpoint,
                None => return Ok(()),
            },
        };
        if *self.notice.borrow() <= checkpoint {
            return self.settle_ends(writer).await;
        }
        let Some((events, _)) = self.read_log(writer, checkpoint)? else {
            return Ok(());
        };
        let can_replace = !self.rotation.successors.is_empty()
            || events
                .iter()
                .any(|event| matches!(event.record, BindingRecord::Bound { old: Some(_), .. }));
        let through = can_replace.then(|| events.last().map_or(checkpoint, |e| e.seq));
        let Some(mut history) = self.read_replacements(writer, through) else {
            return Ok(());
        };
        self.flush(writer)?;
        for (expected, event) in (checkpoint + 1..).zip(&events) {
            if event.seq != expected {
                let found = event.seq;
                return Err(WriterAlarm::BindingGap { expected, found });
            }
            if event.channel_id != self.channel {
                return Err(halt("a binding event names another channel"));
            }
            match current::bound_target(&events, event, &events) {
                current::BoundTarget::Source(source) => {
                    self.refresh_binding(writer, event, &mut history.events)?;
                    self.bind(writer, event, source, &history)?;
                }
                current::BoundTarget::Skipped => {
                    self.commit_event(writer, event, None, None, &history)?
                }
                current::BoundTarget::Waiting => {
                    self.wait_resolution(writer, event);
                    return Ok(());
                }
            }
            if self.pending_alarmed.take().is_some() {
                writer.clear_alarm("binding_pending");
            }
            self.clear_due |= matches!(event.record, BindingRecord::Bound { .. });
        }
        self.settle_ends(writer).await
    }

    async fn settle_ends<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        if !self.log_alarmed {
            writer.clear_alarm("binding_log_unavailable");
        }
        self.settle_cleared(writer)?;
        #[cfg(unix)]
        self.settle_codex_ends(writer).await?;
        Ok(())
    }

    fn log_unavailable(&self, detail: impl Into<String>) -> WriterAlarm {
        WriterAlarm::BindingLogUnavailable {
            checkpoint: self.checkpoint,
            detail: detail.into(),
        }
    }

    fn read_log<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        after: u64,
    ) -> Result<Option<Logged>, WriterAlarm> {
        let (store, from) = (writer.store(), self.names.from(after));
        match self.bindings.binding_events_since(self.channel, from) {
            Ok(events) => {
                self.log_alarmed = false;
                self.names.read(store, events, after, self.checkpoint)
            }
            Err(detail) => {
                if !std::mem::replace(&mut self.log_alarmed, true) {
                    writer.alarm(self.log_unavailable(detail));
                }
                Ok(None)
            }
        }
    }

    fn seed<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<Option<u64>, WriterAlarm> {
        let Some(logged) = self.read_log(writer, 0)? else {
            return Ok(None);
        };
        let seq = self.names.start(writer.store(), &logged)?;
        let seq =
            seq.ok_or_else(|| halt("no binding baseline: no event binds an attached source"))?;
        if self.seed_hops(writer, &logged.1, seq)?.is_none() {
            return Ok(None);
        }
        for reader in &mut self.readers {
            if let Some(next) = self.rotation.successors.get(&reader.key) {
                reader.rotated_at.get_or_insert(Instant::now());
                reader.drain_to = next.drain_to.filter(|end| {
                    reader
                        .capture
                        .as_ref()
                        .is_some_and(|c| c.captured_through() < *end)
                });
            }
        }
        self.current = Current::of(Some(&logged), self.checkpoint);
        Ok(Some(seq))
    }

    fn wait_resolution<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &ChannelWriter<P, L, A>,
        event: &BindingEvent,
    ) {
        writer.clear_alarm("binding_log_unavailable");
        let waited = Utc::now() - event.committed_at;
        let limit = TimeDelta::seconds(PENDING_BIND_ALARM_SECS);
        if waited > limit && self.pending_alarmed != Some(event.seq) {
            self.pending_alarmed = Some(event.seq);
            writer.alarm(WriterAlarm::BindingPending {
                seq: event.seq,
                committed_at: event.committed_at,
            });
        }
    }

    fn bind<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        event: &BindingEvent,
        new: &SourceId,
        history: &reader_count::ReplacementHistory,
    ) -> Result<(), WriterAlarm> {
        let BindingRecord::Bound {
            old,
            cause,
            parent_hint,
            ..
        } = &event.record
        else {
            return Err(halt("a non-bind event cannot attach a source"));
        };
        let (old, cause, parent_hint) = (old.as_ref(), *cause, parent_hint.as_ref());
        for source in old.into_iter().chain(parent_hint).chain([new]) {
            self.guard_selected_reference(writer.store(), source)?;
        }
        let old = old
            .map(|source| self.bind_old(writer.store(), source))
            .transpose()?;
        let mut stored = |source: &SourceId| self.names.bind_name(writer.store(), source);
        let parent_hint = parent_hint.map(&mut stored).transpose()?;
        let new = stored(new)?;
        let (old, parent_hint) = (old.as_ref(), parent_hint.as_ref());
        if self.reader_config.is_some() {
            for source in old.into_iter().chain([&new]) {
                if let Some(index) = self
                    .readers
                    .iter()
                    .position(|r| r.source == *source && r.dormant.is_some())
                {
                    self.wake(writer, index)?;
                }
            }
        }
        let key = source_key(&new);
        let cursor = writer.store().cursor(&new).cloned();
        if cursor.is_none() && !self.rotation.links.contains_key(&key) {
            use crate::services::session_host::terminal_choice::handed_over_at;
            let store = writer.store();
            let log = self.bindings.binding_events_since(self.channel, 0);
            let attached = |source: &SourceId| store.cursor(source).is_some();
            let unread = past_bind::unread_before(log.as_deref().ok(), event.seq, &new, attached);
            let handed_over = (!unread)
                .then(|| handed_over_at(self.channel, &new.session_id, &new.path, 0))
                .flatten();
            let parent = parent_hint.filter(|parent| {
                handed_over.is_none()
                    && !matches!(cause, BindingCause::Clear | BindingCause::Startup)
                    && **parent != new
                    && store.cursor(parent).is_some()
            });
            let boundary = past_bind::first_boundary(cause, parent.is_some(), unread, handed_over);
            let link = SourceLink {
                source: new.clone(),
                seq: event.seq,
                parent: parent.cloned(),
                committed_at: event.committed_at,
                hot_candidate: (self.provider == ShadowProvider::Claude
                    && cause == BindingCause::Unknown
                    && handed_over.is_none()
                    && !unread
                    && parent.is_none()
                    && event.channel_id == self.channel
                    && event.provider == self.provider
                    && !event.tmux_session.is_empty()
                    && !event.execution_nonce.is_empty())
                .then(|| old.filter(|old| **old != new && store.cursor(old).is_some()))
                .flatten()
                .map(|old| claude_boundary::candidate(event, old)),
                boundary,
            };
            if (!self.producer_absent || event.seq > self.view_tail)
                && matches!(link.boundary, Boundary::Pending { .. })
            {
                writer.alarm(WriterAlarm::BoundaryPending {
                    source: new.clone(),
                });
            }
            self.rotation.links.insert(key.clone(), link);
        }
        let refined = self.plan_refinement(writer.store(), event, &new, parent_hint)?;
        let was_refined = refined.is_some();
        if let Some(refined) = &refined {
            self.rotation
                .links
                .insert(key.clone(), refined.after.clone());
        }
        self.rotation.successors.remove(&key);
        if let Some(r) = self.readers.iter_mut().find(|r| r.source == new) {
            (r.rotated_at, r.quiet, r.drain_to, r.growth_alarmed) = (None, None, None, false);
        }
        let settled = old.is_some_and(|old| self.prelaunch_predecessor(writer.store(), old, &new));
        if let Some(old) = old.filter(|old| **old != new && !settled) {
            let through = writer
                .store()
                .cursor(old)
                .ok_or_else(|| halt("a bind names an old source this channel never read"))?
                .captured_through;
            let old_key = source_key(old);
            let reader = self.readers.iter_mut().find(|r| r.source == *old);
            let next = Successor {
                seq: Some(event.seq),
                tmux_session: Some(event.tmux_session.clone()),
                drain_to: reader.as_ref().and_then(|reader| reader.backlog_end()),
                ..new.clone().into()
            };
            if let Some(reader) = reader {
                (reader.rotated_at, reader.growth_alarmed) = (Some(Instant::now()), false);
                reader.drain_to = next.drain_to.filter(|end| through < *end);
            }
            self.rotation.successors.insert(old_key, next);
        }
        let parked = cursor.as_ref().is_some_and(|cursor| !cursor.retired)
            && self.is_parked(&new)
            && (event.seq > self.view_tail || was_refined);
        let parked_alarm = || halt("a parked source was bound again; restart to revalidate it");
        if parked && !was_refined {
            return Err(parked_alarm());
        }
        let first = cursor.is_none();
        let (changed, capture) = match cursor {
            None => {
                let cursor = Cursor::initial(new.clone());
                let capture =
                    owe::open_native(&mut self.native, self.channel, self.provider, &cursor)
                        .map_err(|error| Reopen::unread_at(error, &new, "bound source"))?;
                (Some(cursor), Some(capture))
            }
            Some(cursor) if cursor.retired => {
                let (capture, _) = self.retired_capture(&cursor)?;
                (
                    Some(Cursor {
                        retired: false,
                        ..cursor
                    }),
                    capture,
                )
            }
            Some(_) => (None, None),
        };
        let reopened = changed.is_some() && !first;
        self.commit_event(writer, event, changed, refined, history)?;
        if event.seq > self.view_tail {
            self.producer_absent = false;
        }
        self.current = Current::Known(new.clone());
        if was_refined {
            self.prefix_seen.remove(&key);
            self.refined.push(new.clone());
        }
        if first {
            self.readers.push(Reader::new(new, capture));
        } else if reopened {
            self.reset_retired_reader(&new, capture);
        }
        if parked {
            return Err(parked_alarm());
        }
        Ok(())
    }

    fn commit_event<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        event: &BindingEvent,
        cursor: Option<Cursor>,
        refined: Option<RefinedLink>,
        history: &reader_count::ReplacementHistory,
    ) -> Result<(), WriterAlarm> {
        let proved = self.prove(event);
        self.replacement_complete = history.project(&mut self.rotation, event.seq);
        writer
            .store()
            .commit_binding(&self.rotation, event.seq, cursor, refined)
            .map_err(halted("rotation"))?;
        self.checkpoint = Some(event.seq);
        self.wake_proven(writer, proved)
    }

    fn prelaunch_predecessor(&self, store: &ChannelStore, old: &SourceId, new: &SourceId) -> bool {
        let Some(floor) = store.init().binding_floor(None) else {
            return false;
        };
        let log = self.bindings.binding_events_since(self.channel, 0);
        let only_settled = log.is_ok_and(|events| {
            let binds = events.iter().filter(|e| bound_source(e) == Some(old));
            let mut binds = binds.peekable();
            binds.peek().is_some() && binds.all(|event| event.seq <= floor)
        });
        old != new && !same_file(old, new) && store.cursor(old).is_none() && only_settled
    }

    fn bind_old(
        &mut self,
        store: &ChannelStore,
        source: &SourceId,
    ) -> Result<SourceId, WriterAlarm> {
        let parked = self.names.stored_name(store, source).filter(|stored| {
            self.is_parked(stored) && stored.session_id.is_empty() && !source.session_id.is_empty()
        });
        if let (Some(stored), Some(checkpoint)) = (parked, self.checkpoint) {
            let confirmed = self
                .bindings
                .binding_events_since(self.channel, 0)
                .ok()
                .and_then(|raw| {
                    if checkpoint > raw.last().map_or(0, |event| event.seq)
                        || raw
                            .iter()
                            .enumerate()
                            .any(|(index, event)| event.seq != index as u64 + 1)
                    {
                        return None;
                    }
                    let mut applied = Names::new(self.provider);
                    applied
                        .read(store, raw, 0, Some(checkpoint))
                        .ok()
                        .flatten()
                        .filter(|_| {
                            applied.session(&stored) == source.session_id
                                && applied.stored_name(store, source).as_ref() == Some(&stored)
                        })
                        .map(|_| stored)
                });
            if let Some(stored) = confirmed {
                return Ok(stored);
            }
        }
        self.names.bind_name(store, source)
    }

    fn reset_retired_reader(&mut self, source: &SourceId, capture: Option<SourceCapture>) {
        self.clear_due = true;
        self.codex_end_due = true;
        if let Some(reader) = self.readers.iter_mut().find(|r| r.source == *source) {
            (reader.retired_watch, reader.quiet) = (None, None);
            if let Some(capture) = capture {
                reader.capture = Some(capture);
            }
        }
    }

    pub(super) fn stalled(&self, deriver: &UnitDeriver) -> Option<SourceId> {
        if !deriver.has_unsealed() {
            return None;
        }
        let holds = |old: &Reader| {
            let successor = self.rotation.successors.get(&source_key(&old.source));
            let successor =
                successor.and_then(|s| self.readers.iter().find(|r| r.source == s.source));
            successor.is_some_and(Reader::reading)
        };
        let stuck = |old: &&Reader| old.pending.is_some() && old.drain_to.is_some() && holds(old);
        self.readers
            .iter()
            .find(stuck)
            .map(|old| old.source.clone())
    }

    fn pend_at_end(&mut self, key: &str, end: u64) {
        let undecided = self.rotation.links.get(key);
        if undecided.is_some_and(|link| link.boundary == Boundary::Undecided) {
            self.pend(key, end);
        }
    }

    fn pend(&mut self, key: &str, at: u64) {
        if !self.producer_absent
            && let Some(link) = self.rotation.links.get(key)
        {
            let source = link.source.clone();
            self.raised.push(WriterAlarm::BoundaryPending { source });
        }
        let mut candidates = vec![0, at];
        candidates.dedup();
        self.decide(key, Boundary::Pending { candidates });
    }

    fn decide(&mut self, key: &str, boundary: Boundary) {
        if let Some(link) = self.rotation.links.get_mut(key) {
            link.boundary = boundary;
        }
        self.prefix_seen.remove(key);
        self.dirty = true;
    }

    fn flush<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        if self.checkpoint.is_some() && std::mem::take(&mut self.dirty) {
            let written = writer.store().write_rotation(&self.rotation);
            written.map_err(halted("rotation"))?;
        }
        self.raised.drain(..).for_each(|alarm| writer.alarm(alarm));
        Ok(())
    }

    async fn reconcile_boundary_pending<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
        boot: bool,
    ) -> Result<(), WriterAlarm> {
        let mut closed = Vec::new();
        for (key, link) in &self.rotation.links {
            let source = &link.source;
            if !self.resume_selected(source) || !matches!(link.boundary, Boundary::Pending { .. }) {
                continue;
            }
            let Some(cursor) = writer.store().cursor(source) else {
                continue;
            };
            let through = cursor.captured_through;
            let current = matches!(&self.current, Current::Known(active) if active == source);
            let replaced = self.current.historical(source)
                && self
                    .rotation
                    .successors
                    .get(key)
                    .is_some_and(|next| next.proof.is_some() || next.replaced_by.is_some());
            let absent = self.producer_absent && matches!(self.current, Current::Known(_));
            let end = deriver.restart_projection().ended_prefix(cursor, link.seq);
            if !self.retention_caught_up() || !(absent || replaced || end.is_some()) {
                if boot && current && !cursor.retired && !self.producer_absent {
                    writer.alarm(WriterAlarm::BoundaryPending {
                        source: source.clone(),
                    });
                }
                continue;
            }
            let from = if absent || replaced {
                let drained = self.readers.iter().any(|reader| {
                    reader.key == *key
                        && reader.quiescent()
                        && (cursor.retired
                            || reader.parked
                            || reader.backlog_end() == Some(through)
                            || reader.dormant.is_some()
                                && Fingerprint::path(source).is_ok_and(|fp| fp.len == through))
                });
                if !drained {
                    continue;
                }
                through
            } else if let Some(cut) = end {
                cut
            } else {
                continue;
            };
            let std::task::Poll::Ready(missed) = writer
                .store()
                .first_missed_output(link, self.provider, from)
                .map_err(halted("pending output"))?
            else {
                continue;
            };
            if let Some(at) = missed
                && !writer.alarms.missed_output(self.channel, source, at)
            {
                continue;
            }
            writer
                .store()
                .close_ended_boundary(link, from)
                .map_err(halted("ended boundary"))?;
            closed.push((source.clone(), from < through));
        }
        if !closed.is_empty() {
            self.rotation = writer.store().rotation().map_err(halted("rotation"))?;
            for (source, replay) in closed {
                if replay {
                    self.replay_boundary(writer, deriver, owed, &source).await?;
                }
            }
        }
        let store = writer.store();
        let count = self
            .rotation
            .links
            .iter()
            .filter(|(key, link)| {
                self.resume_selected(&link.source)
                    && (matches!(link.boundary, Boundary::Pending { .. })
                        || self.retired_lineage_pending(store, key))
            })
            .count();
        writer.reconcile_boundary_pending(count);
        Ok(())
    }
}
#[cfg(any(test, feature = "test-support"))]
pub(super) fn run_for_test<F: std::future::Future>(future: F) -> F::Output {
    if tokio::runtime::Handle::try_current().is_ok() {
        futures::executor::block_on(future)
    } else {
        crate::test_support::serial_runtime::run(|| (), future)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<B: BindingEvents> Sources<B> {
    pub fn follow<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        run_for_test(self.follow_async(writer))
    }

    pub fn capture<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        deriver: &mut UnitDeriver,
        owed: &mut impl Owe,
    ) -> Result<(), WriterAlarm> {
        run_for_test(self.capture_async(writer, deriver, owed))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod probe {
    use super::{Instant, SourceId, Sources};

    pub(crate) fn rotated_at<B>(
        sources: &Sources<B>,
        source: &SourceId,
    ) -> Option<Option<Instant>> {
        let reader = sources.readers.iter().find(|r| r.source == *source);
        reader.map(|r| r.rotated_at)
    }
    pub(crate) fn reading_count<B>(sources: &Sources<B>) -> usize {
        sources
            .readers
            .iter()
            .filter(|reader| reader.reading())
            .count()
    }

    pub fn reading<B>(sources: &Sources<B>, source: &SourceId) -> bool {
        sources
            .readers
            .iter()
            .any(|r| r.source == *source && r.reading())
    }

    pub(crate) fn keep_barrier<B>(sources: &mut Sources<B>, source: &SourceId, end: u64) {
        let reader = sources
            .readers
            .iter_mut()
            .find(|r| r.source == *source)
            .unwrap();
        reader.capture = None;
        reader.drain_to = Some(end);
    }

    pub(crate) fn quiet<B>(sources: &mut Sources<B>, source: &SourceId) -> bool {
        sources
            .readers
            .iter()
            .find(|r| r.source == *source)
            .unwrap()
            .quiet
            .is_some()
    }
    pub fn validating<B>(sources: &Sources<B>) -> bool {
        sources.validation.is_some()
    }
    pub fn jobs_started<B>(sources: &Sources<B>) -> usize {
        sources.jobs_started
    }
    pub(crate) fn hold_validation<B>(sources: &mut Sources<B>, hold: bool) {
        sources.hold_validation = hold;
    }
    pub fn ready<B>(sources: &Sources<B>) -> bool {
        sources
            .validation
            .as_ref()
            .is_some_and(|v| v.ready.load(std::sync::atomic::Ordering::Acquire))
    }
    pub(crate) fn apply_validation<
        B: super::BindingEvents,
        P: super::DiscordPort,
        L: super::DeliveryLease,
        A: super::AlarmSink,
    >(
        sources: &mut Sources<B>,
        writer: &mut super::ChannelWriter<P, L, A>,
        now: std::time::SystemTime,
    ) -> Result<Option<usize>, super::WriterAlarm> {
        sources.validation_result(writer, now)
    }
    pub(crate) fn observed_at<B>(
        sources: &Sources<B>,
        source: &SourceId,
    ) -> Option<std::time::SystemTime> {
        sources
            .readers
            .iter()
            .find(|r| r.source == *source)
            .and_then(|r| r.observation.as_ref())
            .map(|w| w.observed_at)
    }
}

mod archive_eof;
pub(super) mod retained_capture;
