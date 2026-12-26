//! Physical ends are scoped to the old binding and applied between captured records.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::binding::{BindingEvent, BindingEvents, bound_source};
use super::deliver::ChannelWriter;
use super::input_notices::NoticeOrigin;
use super::pieces::UnitDeriver;
use super::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use crate::services::agent_protocol::claude_record::ClaudeRecord;
use crate::services::tui_o::shadow::capture::{
    FileMatch, Fingerprint, SourceCapture, file_match, stat,
};
use crate::services::tui_o::shadow::identity::{RecordFact, row_key};
use crate::services::tui_o::shadow::seal::{TurnEvent, TurnTracker};
use crate::services::tui_o::shadow::{
    CapturedRecord, ShadowProvider, SourceAnomalyKind, SourceBinding, SourceId, UnitKey,
};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::restart_end::{self, RestartEnd};
use crate::services::tui_o::store::spool::{Cursor, SpoolFrame};

pub(crate) fn same_source(left: &SourceId, right: &SourceId) -> bool {
    left.session_id == right.session_id
        && left.path == right.path
        && file_match(left, (right.dev, right.ino)) != FileMatch::Other
}

pub(super) fn scope_matches(
    end: &RestartEnd,
    event: &BindingEvent,
    binding: &SourceBinding,
) -> bool {
    end.channel == binding.channel_id
        && end.provider == binding.provider
        && same_source(&end.source, &binding.source)
        && event.channel_id == end.channel
        && event.provider == end.provider
        && event.seq == end.binding_seq
        && event.tmux_session == end.tmux_session
        && event.execution_nonce == end.execution_nonce
        && bound_source(event) == Some(&end.source)
}

pub(super) fn scoped_end(
    binding: &SourceBinding,
    event: &BindingEvent,
    end_id: String,
    (cutoff, prefix_hash): (u64, String),
    (open_after, native_turn_id): (u64, Option<String>),
) -> Result<RestartEnd, String> {
    let end = RestartEnd {
        end_id,
        channel: binding.channel_id,
        provider: binding.provider,
        source: binding.source.clone(),
        tmux_session: event.tmux_session.clone(),
        execution_nonce: event.execution_nonce.clone(),
        binding_seq: event.seq,
        cutoff,
        prefix_hash,
        open_after,
        native_turn_id,
        failure: None,
    };
    if !scope_matches(&end, event, binding) {
        return Err("restart binding changed".into());
    }
    Ok(end)
}

#[derive(Clone, Debug)]
pub struct VerifiedEnd {
    end: RestartEnd,
    snapshot: Option<Fingerprint>,
    captured: bool,
    deferred_retired: bool,
    pub(super) tail: Option<Arc<CapturedRecord>>,
    previous: u64,
}

impl std::ops::Deref for VerifiedEnd {
    type Target = RestartEnd;
    fn deref(&self) -> &RestartEnd {
        &self.end
    }
}

impl VerifiedEnd {
    fn recover_spooled(&mut self, store: &mut ChannelStore) -> Result<(), WriterAlarm> {
        if self.snapshot.is_some()
            || self.captured
            || store
                .cursor(&self.source)
                .is_none_or(|c| c.captured_through < self.cutoff)
        {
            return Ok(());
        }
        let source = self.source.clone();
        let base = store
            .init()
            .sources
            .iter()
            .find(|init| init.source_id == source)
            .map_or(0, |init| init.delivery_start)
            .max(store.ledger().gc_through(&source).unwrap_or(0));
        if base >= self.cutoff {
            self.captured = true;
            return Ok(());
        }
        let retained_prefix = base != 0
            && (self.deferred_retired
                || matches!(
                    Fingerprint::path(&source),
                    Err((SourceAnomalyKind::Missing, _))
                ));
        let mut prefix = (base == 0).then(Sha256::new);
        let mut through = base;
        let mut complete = true;
        store
            .for_each_frame(&source, |frame, _| {
                if frame.start() >= self.cutoff || frame.start() != through || self.captured {
                    return;
                }
                let end = frame.end();
                let SpoolFrame::Record(record) = frame else {
                    prefix = None;
                    complete = false;
                    through = end;
                    return;
                };
                if record.end <= self.cutoff {
                    record.hash_into(&mut prefix, &mut through);
                } else {
                    let width = (self.cutoff - record.start) as usize;
                    if let Some(hash) = &mut prefix {
                        hash.update(&record.line[..width]);
                    }
                    through = self.cutoff;
                }
                if through == self.cutoff
                    && (retained_prefix
                        && (!self.deferred_retired || complete)
                        && (record.end == self.cutoff
                            || (self.deferred_retired
                                && self.cutoff.checked_add(1) == Some(record.end)))
                        || prefix.as_ref().is_some_and(|hash| {
                            hex::encode(hash.clone().finalize()) == self.prefix_hash
                        }))
                {
                    self.captured = true;
                    if self.cutoff < record.end {
                        let start = record.start.max(self.previous);
                        self.tail = Some(Arc::new(CapturedRecord {
                            start,
                            end: self.cutoff,
                            line: record.line[(start - record.start) as usize
                                ..(self.cutoff - record.start) as usize]
                                .to_vec(),
                        }));
                    }
                }
            })
            .map_err(|e| WriterAlarm::Halted {
                detail: format!("restart spool: {e:?}"),
            })?;
        Ok(())
    }

    fn available(&self, capture: Option<&SourceCapture>) -> bool {
        self.captured
            || self.snapshot.as_ref().is_some_and(|snapshot| {
                let Some(tail) = self.tail.as_deref() else {
                    return true;
                };
                let current = match capture {
                    Some(reader) => {
                        let start = reader.captured_through().max(tail.start);
                        let end = reader.read_through().min(tail.end);
                        if start < end {
                            let offset = (start - reader.captured_through()) as usize;
                            let wanted = (start - tail.start) as usize;
                            let len = (end - start) as usize;
                            if reader.tail()[offset..offset + len]
                                != tail.line[wanted..wanted + len]
                            {
                                return false;
                            }
                        }
                        reader.fingerprint()
                    }
                    None => std::fs::File::open(&self.source.path)
                        .and_then(|file| Fingerprint::of(&stat::file(&file)?)),
                };
                current.as_ref().ok() == Some(snapshot) && self.native_current(&self.source)
            })
    }

    pub(crate) fn renewed(&self) -> Option<Self> {
        let mut renewed = self.clone();
        let (snapshot, tail) = checked_snapshot(self, self.previous)?;
        if tail.as_ref() != self.tail.as_deref() {
            return None;
        }
        renewed.snapshot = Some(snapshot);
        Some(renewed)
    }

    pub(crate) fn native_snapshot(&self) -> Option<&Fingerprint> {
        self.snapshot.as_ref()
    }

    pub(crate) fn native_current(&self, source: &SourceId) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| Fingerprint::path(source).as_ref().ok() == Some(snapshot))
    }

    pub(crate) fn accepts_prefix(&self, prefix: Option<&Sha256>, source: &SourceId) -> bool {
        match prefix {
            Some(hash) => hex::encode(hash.clone().finalize()) == self.prefix_hash,
            None => {
                self.captured
                    || self.snapshot.as_ref().is_some_and(|snapshot| {
                        Fingerprint::path(source).as_ref().ok() == Some(snapshot)
                    })
            }
        }
    }
}

fn rejected(end: &RestartEnd, reason: impl std::fmt::Display) {
    tracing::warn!(end_id = %end.end_id, reason = %reason, "restart end not applied");
}

fn checked_snapshot(
    end: &RestartEnd,
    previous: u64,
) -> Option<(Fingerprint, Option<CapturedRecord>)> {
    restart_end::checked_snapshot(end, previous)
        .inspect_err(|e| rejected(end, e))
        .ok()
}

pub(super) fn verified_observed(
    end: RestartEnd,
    previous: u64,
    observed: &Fingerprint,
) -> Result<VerifiedEnd, String> {
    if end.open_after <= previous || end.open_after > end.cutoff || end.cutoff != observed.len {
        return Err("restart end is outside the observed window".into());
    }
    let (snapshot, tail) =
        restart_end::checked_snapshot(&end, previous).map_err(|error| error.to_string())?;
    if snapshot != *observed {
        return Err("restart end is outside the observed source".into());
    }
    Ok(VerifiedEnd {
        end,
        snapshot: Some(snapshot),
        deferred_retired: false,
        captured: false,
        tail: tail.map(Arc::new),
        previous,
    })
}

/// Called on a worker before folding native records; the current resume nonce may be newer.
pub fn validated(
    ends: Vec<RestartEnd>,
    history: &[BindingEvent],
    binding: &SourceBinding,
) -> Result<Vec<VerifiedEnd>, String> {
    let mut checked = validated_durable(ends, history, binding)?;
    checked.retain(|end| end.tail.is_none());
    Ok(checked)
}

pub fn validated_durable(
    ends: Vec<RestartEnd>,
    history: &[BindingEvent],
    binding: &SourceBinding,
) -> Result<Vec<VerifiedEnd>, String> {
    verify(ends, history, Some(binding), &[])
}

pub fn durable_for_binding(
    root: &std::path::Path,
    history: &[BindingEvent],
    binding: &SourceBinding,
    binding_seq: u64,
) -> Result<Vec<VerifiedEnd>, String> {
    let mut records = restart_end::read_durable(root, binding.channel_id)?;
    records.retain(|end| {
        end.provider == binding.provider && same_source(&end.source, &binding.source)
    });
    let count = records.len();
    let verified = validated_durable(records, history, binding)?;
    if verified.len() != count || verified.iter().any(|end| end.binding_seq > binding_seq) {
        return Err("unverified previous physical end".into());
    }
    Ok(verified)
}

fn verify(
    mut ends: Vec<RestartEnd>,
    history: &[BindingEvent],
    binding: Option<&SourceBinding>,
    cursors: &[Cursor],
) -> Result<Vec<VerifiedEnd>, String> {
    let writer = binding.is_none();
    ends.sort_by_key(|e| (e.binding_seq, e.cutoff));
    let mut checked: Vec<VerifiedEnd> = Vec::new();
    for mut end in ends {
        let cursor = cursors.iter().find(|c| same_source(&c.source, &end.source));
        let stored = SourceBinding {
            channel_id: end.channel,
            provider: end.provider,
            source: cursor.map_or_else(|| end.source.clone(), |c| c.source.clone()),
        };
        let binding = binding.unwrap_or(&stored);
        if !history
            .iter()
            .any(|event| scope_matches(&end, event, binding))
        {
            let reason = "binding scope mismatch";
            if same_source(&binding.source, &end.source) {
                rejected(&end, reason);
            } else {
                tracing::debug!(end_id = %end.end_id, reason = %reason, "restart end not applied");
            }
            continue;
        }
        end.source = binding.source.clone();
        let previous = checked
            .iter()
            .rev()
            .find(|old| old.source == end.source && old.failure.is_none())
            .map_or(0, |old| old.cutoff);
        if end.open_after > end.cutoff || end.open_after == 0 {
            rejected(&end, "invalid opener");
            continue;
        }
        if end.open_after <= previous {
            return Err("conflicting physical end ranges".into());
        }
        let captured = cursor
            .is_some_and(|c| c.captured_through == end.cutoff && c.prefix_hash == end.prefix_hash);
        let deferred_retired = cursor.is_some_and(|cursor| cursor.retired);
        let verified = (!deferred_retired)
            .then(|| checked_snapshot(&end, previous))
            .flatten();
        let (snapshot, tail) = match verified {
            Some((snapshot, tail)) => (Some(snapshot), tail.map(Arc::new)),
            None if writer => (None, None),
            None => continue,
        };
        checked.push(VerifiedEnd {
            snapshot,
            captured: captured
                || cursor.is_some_and(|c| c.captured_through > end.cutoff && tail.is_some()),
            deferred_retired,
            tail,
            previous,
            end,
        });
    }
    Ok(checked)
}

struct Window {
    tracker: TurnTracker,
    open_after: Option<u64>,
    native_id: Option<String>,
    keys: BTreeSet<UnitKey>,
    last: Option<CapturedRecord>,
    failure: Option<(serde_json::Value, Range<u64>)>,
    latest_prompt: Option<u64>,
    idle: bool,
    prefix: Option<Sha256>,
    through: u64,
}

pub(super) struct Ended {
    pub source: SourceId,
    pub record: CapturedRecord,
    pub release: BTreeSet<UnitKey>,
    pub failure: Option<(serde_json::Value, Range<u64>)>,
}

impl Window {
    fn close(&mut self) {
        self.tracker = TurnTracker::starting_at(0);
        self.open_after = None;
        self.native_id = None;
        self.keys.clear();
        self.idle = true;
    }

    fn ends_at(&self, end: &VerifiedEnd, source: &SourceId, through: u64) -> bool {
        let reached = match end.failure {
            Some(_) => {
                self.failure.is_some()
                    && self.latest_prompt == Some(end.cutoff)
                    && (end.captured || end.snapshot.is_some())
            }
            None => {
                end.cutoff == through
                    && end.accepts_prefix(self.prefix.as_ref(), source)
                    && (self.last.as_ref()).is_some_and(|record| record.end == end.cutoff)
            }
        };
        reached && self.open_after == Some(end.open_after) && self.native_id == end.native_turn_id
    }
}

#[derive(Default)]
pub(super) struct Projection {
    version: Option<(u64, u64)>,
    ends: Vec<VerifiedEnd>,
    awaiting_regrowth: Vec<SourceId>,
    pub(super) applied: HashSet<String>,
    missed: HashSet<String>,
    windows: HashMap<String, Window>,
}

impl Projection {
    pub(super) fn over(ends: &[VerifiedEnd], source: &SourceId) -> Self {
        let ends = ends.iter().filter(|end| same_source(&end.source, source));
        Self {
            ends: ends.cloned().collect(),
            ..Self::default()
        }
    }

    pub(super) fn end_after(
        &mut self,
        scope: (u64, ShadowProvider),
        source: &SourceId,
        record: &CapturedRecord,
        parsed: Option<&(serde_json::Value, Vec<RecordFact>)>,
    ) -> Option<u64> {
        if self.ends.is_empty() {
            return None;
        }
        self.observe(scope, (source, ""), record, parsed);
        let (mut through, mut ended) = (record.end, None);
        loop {
            ended = self
                .take(source, "", through)
                .map(|end| end.record.end)
                .or(ended);
            let Some((tail, _)) = self.tail(source, through) else {
                break;
            };
            self.observe(scope, (source, ""), &tail, None);
            through = tail.end;
        }
        ended.or_else(|| {
            let captured_tail = self
                .ends
                .iter()
                .any(|end| end.cutoff == record.end && self.applied.contains(&end.end_id));
            captured_tail.then_some(record.end)
        })
    }

    pub(super) fn take(&mut self, source: &SourceId, key: &str, through: u64) -> Option<Ended> {
        if self.ends.is_empty() {
            return None;
        }
        for end in &self.ends {
            if same_source(&end.source, source)
                && end.failure.is_none()
                && through > end.cutoff
                && !self.applied.contains(&end.end_id)
                && self.missed.insert(end.end_id.clone())
            {
                rejected(end, "capture passed the unapplied cutoff");
            }
        }
        let window = self.windows.get_mut(key)?;
        let end = self.ends.iter().find(|end| {
            !self.applied.contains(&end.end_id)
                && same_source(&end.source, source)
                && window.ends_at(end, source, through)
        })?;
        let record = window.last.clone()?;
        let failure = end.failure.as_ref().and_then(|hook| {
            let (mut row, range) = window.failure.take()?;
            if row["error"].is_null() {
                row["error"] = serde_json::json!(hook.error);
            }
            Some((row, range))
        });
        self.applied.insert(end.end_id.clone());
        let keys = std::mem::take(&mut window.keys);
        window.close();
        let release = keys
            .iter()
            .filter(|key| !self.windows.values().any(|other| other.keys.contains(*key)))
            .cloned()
            .collect();
        Some(Ended {
            source: source.clone(),
            record,
            release,
            failure,
        })
    }

    pub(super) fn observe(
        &mut self,
        (channel_id, provider): (u64, ShadowProvider),
        (source, key): (&SourceId, &str),
        record: &CapturedRecord,
        parsed: Option<&(serde_json::Value, Vec<RecordFact>)>,
    ) {
        let window = self
            .windows
            .entry(key.to_owned())
            .or_insert_with(|| Window {
                tracker: TurnTracker::starting_at(record.start),
                idle: record.start == 0,
                prefix: (record.start == 0).then(Sha256::new),
                through: record.start,
                keys: BTreeSet::new(),
                last: None,
                failure: None,
                latest_prompt: None,
                open_after: None,
                native_id: None,
            });
        record.hash_into(&mut window.prefix, &mut window.through);
        if let Some((value, facts)) = parsed {
            let row = row_key(value);
            if ClaudeRecord::new(value).root_prompt() {
                if window.failure.is_some() {
                    window.close();
                }
                window.latest_prompt = Some(record.end);
            }
            if !facts.is_empty() {
                window.failure = ClaudeRecord::new(value)
                    .failed_reply(&source.session_id)
                    .then(|| (value.clone(), record.start..record.end));
            }
            for fact in facts {
                if let RecordFact::Idle(Some(close)) = fact
                    && window.native_id.as_ref().is_some_and(|open| open != close)
                {
                    continue;
                }
                match window.tracker.observe(fact, row.as_ref()) {
                    TurnEvent::Opened(id) => {
                        window.open_after = Some(record.end);
                        window.native_id = Some(id);
                        window.keys.clear();
                        window.idle = false;
                    }
                    TurnEvent::Closed(_) | TurnEvent::StrayIdle | TurnEvent::EdgeTurn => {
                        window.close();
                    }
                    TurnEvent::None if matches!(fact, RecordFact::Idle(_)) => {
                        window.close();
                    }
                    TurnEvent::None
                        if matches!(fact, RecordFact::TurnStart(_))
                            || (row.is_none() && matches!(fact, RecordFact::Prompt(true, _)))
                            || (window.idle && matches!(fact, RecordFact::Assistant)) =>
                    {
                        window.open_after = Some(record.end);
                        window.native_id = None;
                        window.keys.clear();
                        window.idle = false;
                    }
                    _ => {}
                }
                if let RecordFact::Unit(native_key, kind, _)
                | RecordFact::Announced(native_key, kind) = fact
                {
                    window.keys.insert(UnitKey {
                        channel_id,
                        provider,
                        native_key: native_key.clone(),
                        kind: *kind,
                    });
                }
            }
        }
        window.last = Some(record.clone());
    }

    pub(super) fn failed_openers(&self) -> Vec<(SourceId, u64)> {
        self.ends
            .iter()
            .filter(|end| end.failure.is_some())
            .map(|end| (end.source.clone(), end.cutoff))
            .collect()
    }

    pub(super) fn closed_at(&self, key: &str, through: u64) -> bool {
        self.windows.get(key).is_some_and(|window| {
            window.idle
                && window.through == through
                && window.last.as_ref().is_some_and(|last| last.end == through)
        })
    }

    pub(super) fn needs_source_history(&self, source: &SourceId) -> bool {
        self.ends.iter().any(|end| same_source(&end.source, source))
    }

    pub(super) fn forget(&mut self, source: &SourceId) {
        self.ends.retain(|end| !same_source(&end.source, source));
    }

    pub(super) fn ready(&mut self, source: &SourceId, capture: Option<&SourceCapture>) -> bool {
        let mut ready = true;
        for end in self.ends.iter().filter(|end| &end.source == source) {
            if !end.available(capture) {
                if !end.deferred_retired {
                    self.version = None;
                    return false;
                }
                ready = false;
            }
        }
        ready
    }

    pub(super) fn parent_prefix(
        &self,
        parent: &SourceId,
        mut through: u64,
        mut hash: String,
    ) -> Option<(u64, String)> {
        for end in self.ends.iter().filter(|end| &end.source == parent) {
            if !end.available(None) {
                return None;
            }
            if end.tail.as_ref().is_some_and(|tail| tail.start == through) {
                through = end.cutoff;
                hash.clone_from(&end.prefix_hash);
            }
        }
        Some((through, hash))
    }

    pub(super) fn cuts(&self, source: &SourceId, through: u64) -> Vec<u64> {
        self.ends
            .iter()
            .filter(|end| &end.source == source && end.tail.is_some() && end.cutoff <= through)
            .map(|end| end.cutoff)
            .collect()
    }

    pub(super) fn tail(
        &self,
        source: &SourceId,
        start: u64,
    ) -> Option<(Arc<CapturedRecord>, NoticeOrigin)> {
        let end = self.ends.iter().find(|end| {
            &end.source == source && end.tail.as_ref().is_some_and(|tail| tail.start == start)
        })?;
        let origin = NoticeOrigin {
            record: crate::services::tui_o::shadow::SourceRange {
                source: source.clone(),
                start,
                end: end.cutoff,
            },
            logical_session: end.tmux_session.clone(),
            binding_seq: end.binding_seq,
            execution_nonce: end.execution_nonce.clone(),
        };
        Some((end.tail.clone()?, origin))
    }

    pub(super) fn should_derive_tail(&mut self, key: &str, tail: &CapturedRecord) -> bool {
        let window = self.windows.get_mut(key);
        if window
            .as_ref()
            .is_some_and(|window| window.through >= tail.end)
        {
            return false;
        }
        if !serde_json::from_slice::<serde_json::Value>(&tail.line)
            .is_err_and(|error| error.is_eof())
        {
            return true;
        }
        if let Some(window) = window
            && window.through == tail.start
        {
            tail.hash_into(&mut window.prefix, &mut window.through);
            window.last = Some(tail.clone());
        }
        false
    }

    fn current(&self, version: (u64, u64)) -> bool {
        self.version == Some(version)
            && self
                .ends
                .iter()
                .all(|end| end.tail.is_none() || end.captured || end.native_current(&end.source))
    }
}

fn version<B: BindingEvents>(channel: u64, bindings: &B) -> (u64, u64) {
    (
        *restart_end::subscribe(channel).borrow(),
        *bindings.subscribe(channel).borrow(),
    )
}

pub(super) fn capture_current<B: BindingEvents>(
    deriver: &mut UnitDeriver,
    channel: u64,
    bindings: &B,
) -> bool {
    deriver
        .restart_projection()
        .current(version(channel, bindings))
}

fn halted(detail: String) -> WriterAlarm {
    WriterAlarm::Halted { detail }
}

fn durable_ends(
    store: &ChannelStore,
    provider: ShadowProvider,
) -> Result<Vec<RestartEnd>, WriterAlarm> {
    let channel = store.init().channel;
    let mut ends = store.durable_restart_ends().map_err(halted)?;
    ends.retain(|end| end.channel == channel && end.provider == provider);
    Ok(ends)
}

pub(super) fn verified_now(
    store: &mut ChannelStore,
    provider: ShadowProvider,
    history: &[BindingEvent],
) -> Result<Vec<VerifiedEnd>, WriterAlarm> {
    let ends = durable_ends(store, provider)?;
    let cursors: Vec<_> = store.cursors().cloned().collect();
    let mut checked = verify(ends, history, None, &cursors).map_err(halted)?;
    for end in &mut checked {
        end.recover_spooled(store)?;
    }
    Ok(checked)
}

/// Loading precedes both boot replay and capture, so no unit crosses its end before sealing.
pub async fn refresh<P, L, A, B>(
    writer: &mut ChannelWriter<P, L, A>,
    deriver: &mut UnitDeriver,
    bindings: &B,
    provider: ShadowProvider,
) -> Result<(), WriterAlarm>
where
    P: DiscordPort,
    L: DeliveryLease,
    A: AlarmSink,
    B: BindingEvents,
{
    let channel = writer.channel();
    let version = version(channel, bindings);
    let projection = deriver.restart_projection();
    if projection.current(version)
        && !projection.awaiting_regrowth.iter().any(|source| {
            writer
                .store()
                .cursor(source)
                .is_some_and(|cursor| !cursor.retired)
        })
    {
        return Ok(());
    }
    let ends = durable_ends(writer.store(), provider)?;
    if ends.is_empty() {
        deriver.restart_projection().ends.clear();
        deriver.restart_projection().awaiting_regrowth.clear();
        deriver.restart_projection().version = Some(version);
        return Ok(());
    }
    let history = bindings.binding_history(channel).map_err(halted)?;
    let cursors: Vec<_> = writer.store().cursors().cloned().collect();
    let mut checked = tokio::task::spawn_blocking(move || verify(ends, &history, None, &cursors))
        .await
        .map_err(|error| halted(error.to_string()))?
        .map_err(halted)?;
    for end in &mut checked {
        end.recover_spooled(writer.store())?;
    }
    let projection = deriver.restart_projection();
    projection.awaiting_regrowth = checked
        .iter()
        .filter(|end| end.deferred_retired && !end.captured)
        .map(|end| end.source.clone())
        .collect();
    projection.ends = checked;
    projection.version = Some(version);
    Ok(())
}

pub(super) struct BootBacklog {
    pub(super) provider: ShadowProvider,
    pub(super) scan: HashMap<SourceId, BacklogScan>,
}

#[derive(Default)]
pub(super) struct BacklogScan {
    pub(super) native: Option<Fingerprint>,
    pub(super) spool_through: u64,
    pub(super) through: Option<u64>,
    pub(super) open: Option<(u64, Option<String>)>,
    pub(super) closed: Vec<Range<u64>>,
    pub(super) progress: Vec<(ProgressKind, String, Range<u64>)>,
    pub(super) answers: HashSet<String>,
    pub(super) ends: Projection,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum ProgressKind {
    Tool,
    Thinking,
    LegacyThinking,
}
