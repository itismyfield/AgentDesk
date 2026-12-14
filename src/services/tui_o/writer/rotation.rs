//! A bind attaches its source at offset 0; old sources drain until proven stopped.
//! Historical or sessionless missing sources park while their cursor and spool remain retained.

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
    CaptureBatch, CaptureOutcome, CaptureSource, MAX_READ_BYTES, ShadowProvider, SourceId, UnitKind,
};
use crate::services::tui_o::store::cleanup_witness::{CleanupWitness, WITNESS_REFRESH};
use crate::services::tui_o::store::rotation::{
    Boundary, RefinedLink, Rotation, SourceLink, Successor,
};
use crate::services::tui_o::store::spool::{Cursor, SpoolFrame, source_key};
use crate::services::tui_o::store::{ChannelStore, StoreError};

/// A proven old source whose length holds this long after its successor's first record is retired.
pub const RETIRE_QUIET: Duration = Duration::from_secs(10);
/// An old source still growing this long after its rotation alarms; both stay read.
pub const OLD_GROWTH_ALARM: Duration = Duration::from_secs(600);
/// A retired source is watched this long; growth un-retires it.
pub const RETIRED_WATCH: Duration = Duration::from_secs(24 * 60 * 60);
/// Herdr records no Codex end, so its replaced drained source retires after this shorter silence.
pub const HERDR_UNPROVEN_SILENCE: Duration = Duration::from_secs(60 * 60);
pub const MAX_READERS: usize = 3;
const DORMANT_QUIET: Duration = Duration::from_secs(30);
const DORMANT_POLL: Duration = Duration::from_secs(60);
/// A parent consumed past this is not scanned, so a fork of it waits for the operator.
pub const LINEAGE_SCAN_CAP_BYTES: u64 = 256 << 20;
const PENDING_BIND_ALARM_SECS: i64 = 60;

#[path = "rotation/claude_boundary.rs"]
mod claude_boundary;
#[path = "rotation/clear_end.rs"]
mod clear_end;
#[cfg(unix)]
#[path = "rotation/codex_end.rs"]
mod codex_end;
#[cfg(unix)]
#[path = "rotation/codex_fresh.rs"]
mod codex_fresh;
mod current;
#[path = "fork_lineage.rs"]
mod fork_lineage;
mod idle_reader;
mod owe;
mod source_refresh;
use current::Current;
use idle_reader::RetiredWatch;
pub(crate) mod provenance;
#[path = "rotation/reader_count.rs"]
mod reader_count;
#[path = "rotation/readers.rs"]
mod readers;
mod replay_order;
mod scoped;
pub(crate) mod transition;
use fork_lineage::Lineage;
pub use owe::Owe;
use owe::Reader;

/// How a record names a native key: as the unit itself or as an announcement of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Seen {
    Sealed,
    Announced,
}

struct Validation {
    cursor: Cursor,
    fingerprint: Fingerprint,
    observed_at: SystemTime,
    result: mpsc::Receiver<std::io::Result<Fingerprint>>,
    #[cfg(any(test, feature = "test-support"))]
    ready: Arc<std::sync::atomic::AtomicBool>,
}

pub struct Sources<B> {
    #[cfg(any(test, feature = "test-support"))]
    pub replayed: super::ReplaySummary,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) replayed: super::ReplaySummary,
    native: Option<owe::NativeSources>,
    channel: u64,
    provider: ShadowProvider,
    bindings: Arc<B>,
    notice: watch::Receiver<u64>,
    checkpoint: Option<u64>,
    current: Current,
    view_tail: u64,
    rotation: Rotation,
    /// Every attached source, in bind order.
    readers: Vec<Reader>,
    suspension: super::suspension::Suspension,
    /// Parent identities by spool key, kept at the parent's durable cursor.
    lineage: HashMap<String, Lineage>,
    /// Undecided sources that have shown at least one inherited row.
    prefix_seen: HashSet<String>,
    /// Retained Pending bytes to derive once after an explicit hot refinement; resume replays them normally.
    refined: Vec<SourceId>,
    /// Codex Pending sources judged by spool key, with the length then; a refusal holds `u64::MAX`.
    #[cfg(unix)]
    codex_fresh_tried: HashMap<String, u64>,
    /// Boundary decisions and alarms made while deriving, flushed before delivery.
    dirty: bool,
    raised: Vec<WriterAlarm>,
    readers_alarmed: bool,
    /// Per old source key and hop seq, judged at a log tail: whether a later execution replaced
    /// the source's execution in its pane.
    replaced: Option<(u64, reader_count::Judged)>,
    pending_alarmed: Option<u64>,
    /// Set while the binding log cannot be read, so the outage alarms once.
    log_alarmed: bool,
    /// Hop seq and pane of successor records written without them, as the binding log names them.
    legacy_hops: HashMap<String, (u64, String)>,
    /// The history needed to identify legacy hops has not been read successfully yet.
    legacy_hops_unread: bool,
    names: Names,
    pub(super) refreshed: Vec<(SourceId, SourceId)>,
    /// Clear ends published for this channel, and whether they must be matched again.
    clear_notice: watch::Receiver<u64>,
    clear_due: bool,
    codex_end_due: bool,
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

/// Native keys a record would seal or announce; `None` when it cannot be read as units.
fn record_keys(
    provider: ShadowProvider,
    value: &serde_json::Value,
) -> Option<Vec<(String, UnitKind, Seen)>> {
    let mut keys = Vec::new();
    for fact in classify(provider, value) {
        match fact {
            RecordFact::Unit(key, kind, _) => keys.push((key, kind, Seen::Sealed)),
            RecordFact::Announced(key, kind) => keys.push((key, kind, Seen::Announced)),
            RecordFact::Blocked(_) => return None,
            _ => {}
        }
    }
    Some(keys)
}

/// The session a provider record moves its pane to, when the provider sends that record only on
/// leaving the session the pane ran; no other record shows an old source stopped being written.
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
        ShadowProvider::Antigravity => false,
    };
    leaves.then(|| match new {
        BindingTarget::Source(source) => source.session_id.as_str(),
        BindingTarget::Pending {
            payload_session_id, ..
        } => payload_session_id.as_str(),
    })
}

/// The old and new source of a hop O applied for `event`: its own source, or the one the
/// `Resolved` of its Pending names.
fn hop<'a>(
    event: &'a BindingEvent,
    events: &'a [BindingEvent],
) -> Option<(&'a SourceId, &'a SourceId)> {
    let BindingRecord::Bound {
        old: Some(old),
        new,
        ..
    } = &event.record
    else {
        return None;
    };
    let new = match new {
        BindingTarget::Source(source) => source,
        BindingTarget::Pending { .. } => events.iter().find_map(|later| match &later.record {
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } if *resolves_seq == event.seq => Some(source),
            _ => None,
        })?,
    };
    (old != new).then_some((old, new))
}

pub fn bound_source(event: &BindingEvent) -> Option<&SourceId> {
    match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => Some(source),
        _ => None,
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn bound_source_for_test(event: &BindingEvent) -> Option<&SourceId> {
    bound_source(event)
}

/// The last event binding a source `attached` accepts; the binding checkpoint starts there.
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
            channel,
            provider,
            bindings,
            notice,
            checkpoint: None,
            current: Current::Unknown,
            view_tail: 0,
            rotation: Rotation::default(),
            readers: Vec::new(),
            suspension: super::suspension::Suspension::default(),
            lineage: HashMap::new(),
            prefix_seen: HashSet::new(),
            refined: Vec::new(),
            #[cfg(unix)]
            codex_fresh_tried: HashMap::new(),
            dirty: false,
            raised: Vec::new(),
            readers_alarmed: false,
            replaced: None,
            pending_alarmed: None,
            log_alarmed: false,
            legacy_hops: HashMap::new(),
            legacy_hops_unread: false,
            names: Names::new(provider),
            refreshed: Vec::new(),
            clear_notice: crate::services::tui_o::store::clear_end::subscribe(channel),
            clear_due: false,
            codex_end_due: false,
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

    pub fn is_parked(&self, source: &SourceId) -> bool {
        self.readers
            .iter()
            .any(|reader| reader.source == *source && reader.parked)
    }

    /// Selects the cleanup engine explicitly; existing actor callers keep the legacy path.
    #[must_use]
    pub fn with_readers(mut self, config: ReaderConfig) -> Self {
        self.reader_config = Some(config);
        self
    }

    fn seed_hops<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        events: &[BindingEvent],
        checkpoint: u64,
    ) -> Result<(), WriterAlarm> {
        super::historical_hops::validate(events, checkpoint, self.channel)?;
        let suspension = self.suspension.clone();
        super::historical_hops::restore(&mut self.rotation, events, checkpoint, |source| {
            !suspension.contains(source) && writer.store().cursor(source).is_some()
        });
        writer
            .store()
            .commit_binding(&self.rotation, checkpoint, None, None)
            .map_err(halted("binding checkpoint"))?;
        self.checkpoint = Some(checkpoint);
        Ok(())
    }

    /// Takes each unproven record's missing pane and seq from the last applied hop of its old
    /// source; a record that hop does not match stays unproven.
    fn restore_legacy_hops<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        let legacy = |next: &Successor| next.seq.is_none() && next.proof.is_none();
        let Some(checkpoint) = self.checkpoint else {
            self.legacy_hops_unread = false;
            return Ok(());
        };
        if !self.rotation.successors.values().any(legacy) {
            self.legacy_hops_unread = false;
            return Ok(());
        }
        self.legacy_hops_unread = true;
        let Some((_, events)) = self.read_log(writer, 0)? else {
            return Ok(());
        };
        let mut restored = HashMap::new();
        let applied = &events[..events.partition_point(|e| e.seq <= checkpoint)];
        for (key, next) in self.rotation.successors.iter().filter(|(_, n)| legacy(n)) {
            let last = applied.iter().rev().find_map(|e| {
                hop(e, applied)
                    .filter(|(old, _)| source_key(old) == *key)
                    .map(|h| (e, h))
            });
            if let Some((event, _)) = last.filter(|(_, (_, new))| **new == next.source) {
                let pane = (event.seq, event.tmux_session.clone());
                restored.insert(key.clone(), pane);
            }
        }
        self.legacy_hops = restored;
        self.legacy_hops_unread = false;
        Ok(())
    }

    /// Applies binding events past the checkpoint in seq order, stopping at an unresolved bind that
    /// no later hook superseded.
    pub fn follow<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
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
            return self.settle_ends(writer);
        }
        if self.legacy_hops_unread {
            self.restore_legacy_hops(writer)?;
            if self.legacy_hops_unread {
                return Ok(());
            }
        }
        let Some((events, _)) = self.read_log(writer, checkpoint)? else {
            return Ok(());
        };
        self.flush(writer)?;
        let mut expected = checkpoint + 1;
        for event in &events {
            if event.seq != expected {
                let found = event.seq;
                return Err(WriterAlarm::BindingGap { expected, found });
            }
            if event.channel_id != self.channel {
                return Err(halt("a binding event names another channel"));
            }
            match &event.record {
                BindingRecord::Bound {
                    old,
                    cause,
                    parent_hint,
                    ..
                } => {
                    match current::bound_target(&events, event, &events) {
                        current::BoundTarget::Source(source) => {
                            self.refresh_binding(writer, event)?;
                            self.bind(
                                writer,
                                event,
                                old.as_ref(),
                                source.clone(),
                                *cause,
                                parent_hint.as_ref(),
                            )?;
                        }
                        current::BoundTarget::Skipped => {
                            self.commit_event(writer, event, None, None)?
                        }
                        current::BoundTarget::Waiting => {
                            self.wait_resolution(writer, event);
                            return Ok(());
                        }
                    }
                    self.clear_due = true;
                }
                _ => self.commit_event(writer, event, None, None)?,
            }
            expected += 1;
        }
        self.settle_ends(writer)
    }

    fn settle_ends<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<(), WriterAlarm> {
        self.settle_cleared(writer)?;
        #[cfg(unix)]
        self.settle_codex_ends(writer)?;
        Ok(())
    }

    /// Reads binding events past `after`; a failed read alarms once per outage and applies nothing.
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
                    let checkpoint = self.checkpoint;
                    writer.alarm(WriterAlarm::BindingLogUnavailable { checkpoint, detail });
                }
                Ok(None)
            }
        }
    }

    /// Without a checkpoint, the last bind of a source attached at the switch is where O starts;
    /// a log naming none has no baseline, and nothing is captured until one is seeded.
    fn seed<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
    ) -> Result<Option<u64>, WriterAlarm> {
        let Some(logged) = self.read_log(writer, 0)? else {
            return Ok(None);
        };
        let seq = self.names.start(writer.store(), &logged, None)?;
        let no_baseline = "no binding baseline: no event binds a source attached at the switch";
        let seq = seq.ok_or_else(|| halt(no_baseline))?;
        self.seed_hops(writer, &logged.1, seq)?;
        for reader in &mut self.readers {
            if let Some(next) = self.rotation.successors.get(&source_key(&reader.source)) {
                reader.rotated_at.get_or_insert(Instant::now());
                reader.drain_to = next.drain_to.filter(|end| {
                    reader
                        .capture
                        .as_ref()
                        .is_some_and(|c| c.captured_through() < *end)
                });
            }
        }
        Ok(Some(seq))
    }

    fn wait_resolution<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &ChannelWriter<P, L, A>,
        event: &BindingEvent,
    ) {
        let waited = Utc::now() - event.committed_at;
        let limit = TimeDelta::seconds(PENDING_BIND_ALARM_SECS);
        if waited > limit && self.pending_alarmed != Some(event.seq) {
            self.pending_alarmed = Some(event.seq);
            writer.alarm(WriterAlarm::BindingPending { seq: event.seq });
        }
    }

    fn bind<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        event: &BindingEvent,
        old: Option<&SourceId>,
        new: SourceId,
        cause: BindingCause,
        parent_hint: Option<&SourceId>,
    ) -> Result<(), WriterAlarm> {
        for source in old.into_iter().chain(parent_hint).chain([&new]) {
            self.guard_selected_reference(writer.store(), source)?;
        }
        let verified = crate::services::tui_prompt_dedupe::codex_verified::historical_source_proven(
            event, &new,
        );
        // A source an earlier event of this batch attached is the stored name of its file now.
        let old = old
            .map(|source| self.bind_old(writer.store(), source))
            .transpose()?;
        let mut stored = |source: &SourceId| self.names.bind_name(writer.store(), source);
        let parent_hint = parent_hint.map(&mut stored).transpose()?;
        let new = stored(&new)?;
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
            let store = writer.store();
            let parent =
                parent_hint.filter(|parent| **parent != new && store.cursor(parent).is_some());
            let log = self.bindings.binding_events_since(self.channel, 0);
            let attached = |source: &SourceId| store.cursor(source).is_some();
            let unread = past_bind::unread_before(log.as_deref().ok(), event.seq, &new, attached);
            // A verified source an adoption left unread holds old records; it is not owed from 0.
            let boundary = if verified && !unread {
                Boundary::Owed { from: 0 }
            } else {
                past_bind::first_boundary(cause, parent.is_some(), unread)
            };
            // An Unknown bind of its execution's first fresh Codex source is owed as a Startup is.
            #[cfg(unix)]
            let boundary = if cause == BindingCause::Unknown
                && parent.is_none()
                && !unread
                && codex_fresh::held(&boundary)
                && log.as_deref().is_ok_and(|raw| {
                    self.codex_fresh_start(store, &new, event.seq, raw, None)
                        == codex_fresh::Fresh::Proven
                }) {
                Boundary::Owed { from: 0 }
            } else {
                boundary
            };
            let link = SourceLink {
                source: new.clone(),
                seq: event.seq,
                parent: parent.cloned(),
                committed_at: event.committed_at,
                hot_candidate: (self.provider == ShadowProvider::Claude
                    && cause == BindingCause::Unknown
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
            if matches!(link.boundary, Boundary::Pending { .. }) {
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
        // A source bound again leaves its old rotation, so a next one measures its own quiet.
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
                source: new.clone(),
                seq: Some(event.seq),
                tmux_session: Some(event.tmux_session.clone()),
                drain_to: reader.as_ref().and_then(|reader| reader.backlog_end()),
                proof: None,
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
                        .map_err(|error| Reopen::Unread(error).halt_at(&new))?;
                (Some(cursor), Some(capture))
            }
            Some(cursor) if cursor.retired => {
                let capture = self.retired_capture(&cursor)?;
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
        self.commit_event(writer, event, changed, refined)?;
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
    ) -> Result<(), WriterAlarm> {
        let proved = self.prove(event);
        writer
            .store()
            .commit_binding(&self.rotation, event.seq, cursor, refined)
            .map_err(halted("rotation"))?;
        self.checkpoint = Some(event.seq);
        self.wake_proven(writer, proved)
    }

    /// A predecessor a prelaunch init settled: unread, bound at least once and only at or below the
    /// init's own floor, which later checkpoints never raise, and not `new`'s file.
    fn prelaunch_predecessor(&self, store: &ChannelStore, old: &SourceId, new: &SourceId) -> bool {
        let Some(floor) = store.init().binding_floor(None) else {
            return false;
        };
        let log = self.bindings.binding_events_since(self.channel, 0);
        // A source the log never bound was never settled below the floor: its cursor stays owed.
        let only_settled = log.is_ok_and(|events| {
            let binds = events.iter().filter(|e| bound_source(e) == Some(old));
            let mut binds = binds.peekable();
            binds.peek().is_some() && binds.all(|event| event.seq <= floor)
        });
        old != new && !same_file(old, new) && store.cursor(old).is_none() && only_settled
    }

    /// A parked predecessor may use only the alias its applied prefix already confirmed.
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

    fn unretire<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &mut self,
        writer: &mut ChannelWriter<P, L, A>,
        source: &SourceId,
    ) -> Result<(), WriterAlarm> {
        let unset = writer.store().set_retired(source, false);
        unset.map_err(halted("retire"))?;
        let cursor = writer
            .store()
            .cursor(source)
            .cloned()
            .ok_or_else(|| halt("retired source lost its cursor"))?;
        let capture = self.retired_capture(&cursor)?;
        self.reset_retired_reader(source, capture);
        Ok(())
    }

    fn retired_capture(&mut self, cursor: &Cursor) -> Result<Option<SourceCapture>, WriterAlarm> {
        let reader = self
            .readers
            .iter()
            .find(|r| r.source == cursor.source)
            .ok_or_else(|| halt("an attached source has no reader"))?;
        reader
            .capture
            .is_none()
            .then(|| {
                owe::reopen_native(&mut self.native, self.channel, self.provider, cursor)
                    .map_err(|failed| failed.halt_at(&cursor.source))
            })
            .transpose()
    }

    fn reset_retired_reader(&mut self, source: &SourceId, capture: Option<SourceCapture>) {
        if let Some(reader) = self.readers.iter_mut().find(|r| r.source == *source) {
            (reader.retired_watch, reader.quiet) = (None, None);
            if let Some(capture) = capture {
                reader.capture = Some(capture);
            }
        }
    }

    /// An old source the full spool refuses while it holds a successor, with an announced unit
    /// keeping GC off: its sealing record may sit behind the barrier, so no step frees the spool.
    fn stalled(&self, deriver: &UnitDeriver) -> Option<SourceId> {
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

    /// Brings the parent identities a source is judged against to the parent's durable cursor.
    fn sync_parent(
        &mut self,
        key: &str,
        projection: &super::restart_end::Projection,
        consumed: impl Fn(&SourceId) -> Option<(u64, String)>,
    ) {
        let Some(link) = self.rotation.links.get(key) else {
            return;
        };
        let Some(parent) = link.parent.clone() else {
            return;
        };
        let wanted = match &link.boundary {
            Boundary::Undecided => true,
            Boundary::Owed { .. } => matches!(
                self.rotation.link(&parent).map(|l| &l.boundary),
                None | Some(Boundary::Owed { .. })
            ),
            Boundary::Pending { .. } => false,
        };
        if !wanted {
            return;
        }
        let parent_key = source_key(&parent);
        let cached = self.lineage.remove(&parent_key);
        let through = consumed(&parent);
        let automatic = link.hot_candidate.is_some();
        let synced = through.and_then(|(t, hash)| {
            let (t, hash) = projection.parent_prefix(&parent, t, hash)?;
            let cuts = projection.cuts(&parent, t);
            if automatic || !cuts.is_empty() {
                fork_lineage::verified(self.provider, &parent, t, &hash, &cuts)
            } else {
                fork_lineage::sync(cached, self.provider, &parent, t)
            }
        });
        if let Some(lineage) = synced {
            self.lineage.insert(parent_key, lineage);
        }
    }

    /// A source still undecided once its file is read to the end has shown no new row.
    fn pend_at_end(&mut self, key: &str, end: u64) {
        let undecided = self.rotation.links.get(key);
        if undecided.is_some_and(|link| link.boundary == Boundary::Undecided) {
            self.pend(key, end);
        }
    }

    fn pend(&mut self, key: &str, at: u64) {
        if let Some(link) = self.rotation.links.get(key) {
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
        if std::mem::take(&mut self.dirty) {
            let written = writer.store().write_rotation(&self.rotation);
            written.map_err(halted("rotation"))?;
        }
        self.raised.drain(..).for_each(|alarm| writer.alarm(alarm));
        Ok(())
    }

    fn reconcile_boundary_pending<P: DiscordPort, L: DeliveryLease, A: AlarmSink>(
        &self,
        writer: &ChannelWriter<P, L, A>,
    ) {
        let count = self
            .rotation
            .links
            .values()
            .filter(|link| {
                matches!(link.boundary, Boundary::Pending { .. })
                    && self.resume_selected(&link.source)
            })
            .count();
        writer.reconcile_boundary_pending(count);
    }

    /// Sources whose segments may be collected, with how many to keep; parked readers and
    /// undecided or pending boundaries keep their spool.
    pub fn collectable(&self) -> Vec<(SourceId, usize)> {
        let decided = |reader: &&Reader| {
            let link = self.rotation.link(&reader.source);
            link.is_none_or(|link| matches!(link.boundary, Boundary::Owed { .. }))
        };
        let keep = |reader: &Reader| usize::from(reader.pending.is_none());
        let readers = self
            .readers
            .iter()
            .filter(|reader| !reader.parked)
            .filter(decided);
        readers.map(|r| (r.source.clone(), keep(r))).collect()
    }
}
#[cfg(any(test, feature = "test-support"))]
pub mod probe {
    //! Reads a live reader's rotation start, which no store row or alarm shows.
    use super::{Instant, SourceId, Sources};

    pub(crate) fn rotated_at<B>(
        sources: &Sources<B>,
        source: &SourceId,
    ) -> Option<Option<Instant>> {
        let reader = sources.readers.iter().find(|r| r.source == *source);
        reader.map(|r| r.rotated_at)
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
mod retained_capture;
