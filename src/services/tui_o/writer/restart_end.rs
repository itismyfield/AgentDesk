//! Physical ends are scoped to the old binding and applied between captured records.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::binding::{BindingEvent, BindingEvents, BindingRecord, BindingTarget};
use super::deliver::ChannelWriter;
use super::pieces::UnitDeriver;
use super::rotation::Owe;
use super::{AlarmSink, DeliveryLease, DiscordPort, WriterAlarm};
use crate::services::tui_o::shadow::capture::{
    FileMatch, Fingerprint, file_identity, file_match, hash_record,
};
use crate::services::tui_o::shadow::identity::{RecordFact, row_key};
use crate::services::tui_o::shadow::seal::{TurnEvent, TurnTracker};
use crate::services::tui_o::shadow::{
    CapturedRecord, ShadowProvider, SourceBinding, SourceId, UnitKey,
};
use crate::services::tui_o::store::restart_end::{self, RestartEnd};
use crate::services::tui_o::store::spool::source_key;

pub(crate) fn same_source(left: &SourceId, right: &SourceId) -> bool {
    left.session_id == right.session_id
        && left.path == right.path
        && file_match(left, (right.dev, right.ino)) != FileMatch::Other
}

fn scope_matches(end: &RestartEnd, event: &BindingEvent, binding: &SourceBinding) -> bool {
    let source = match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => Some(source),
        _ => None,
    };
    end.channel == binding.channel_id
        && end.provider == binding.provider
        && same_source(&end.source, &binding.source)
        && event.channel_id == end.channel
        && event.provider == end.provider
        && event.seq == end.binding_seq
        && event.tmux_session == end.tmux_session
        && event.execution_nonce == end.execution_nonce
        && source == Some(&end.source)
}

type Snapshot = (Fingerprint, Arc<[u8]>);

#[derive(Clone, Debug)]
pub struct VerifiedEnd {
    end: RestartEnd,
    snapshot: Option<Snapshot>,
    captured: bool,
}

impl std::ops::Deref for VerifiedEnd {
    type Target = RestartEnd;
    fn deref(&self) -> &RestartEnd {
        &self.end
    }
}

impl VerifiedEnd {
    pub(crate) fn renewed(&self) -> Option<Self> {
        let mut renewed = self.clone();
        renewed.snapshot = Some(checked_snapshot(self)?);
        Some(renewed)
    }

    pub(crate) fn native_snapshot(&self) -> Option<&Fingerprint> {
        self.snapshot.as_ref().map(|(snapshot, _)| snapshot)
    }

    pub(crate) fn tail(&self) -> &[u8] {
        self.snapshot
            .as_ref()
            .map_or(&[], |(_, tail)| tail.as_ref())
    }

    pub(crate) fn native_current(&self, source: &SourceId) -> bool {
        self.native_snapshot()
            .is_some_and(|snapshot| Fingerprint::path(source).as_ref().ok() == Some(snapshot))
    }

    pub(crate) fn accepts_prefix(&self, prefix: Option<&Sha256>, source: &SourceId) -> bool {
        match prefix {
            Some(hash) => hex::encode(hash.clone().finalize()) == self.prefix_hash,
            None => self.captured || self.native_current(source),
        }
    }
}

fn prefix_matches(end: &RestartEnd) -> Result<Option<Snapshot>, String> {
    for _ in 0..2 {
        let file = match std::fs::File::open(&end.source.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let before = file.metadata().map_err(|error| error.to_string())?;
        if file_match(&end.source, file_identity(&before)) == FileMatch::Other
            || before.len() < end.cutoff
        {
            return Ok(None);
        }
        let snapshot = Fingerprint::of(&before).map_err(|error| error.to_string())?;
        let (hash, tail) = restart_end::prefix(&file, end.cutoff)?;
        let mut next = [0];
        if !tail.is_empty()
            && snapshot.len > end.cutoff
            && ((&file).read_exact(&mut next).is_err() || next != [b'\n'])
        {
            return Ok(None);
        }
        #[cfg(test)]
        AFTER_HASH.with_borrow_mut(|hook| {
            if let Some(hook) = hook.take() {
                hook();
            }
        });
        let after = std::fs::metadata(&end.source.path).map_err(|error| error.to_string())?;
        let after = Fingerprint::of(&after).map_err(|error| error.to_string())?;
        if (after.dev, after.ino) != (snapshot.dev, snapshot.ino)
            || after.len < end.cutoff
            || (after.len == snapshot.len && after != snapshot)
        {
            return Err("restart prefix changed while being verified".into());
        }
        if hash != end.prefix_hash {
            return Ok(None);
        }
        // A growth observation needs a fresh read before it can replace the verified snapshot.
        if after.len != snapshot.len {
            continue;
        }
        if !tail.is_empty() {
            restart_end::complete_tail(end.provider, &tail)?;
        }
        return Ok(Some((after, tail.into())));
    }
    Err("restart prefix changed while being verified".into())
}

fn rejected(end: &RestartEnd, reason: impl std::fmt::Display) {
    tracing::warn!(end_id = %end.end_id, reason = %reason, "restart end not applied");
}

fn checked_snapshot(end: &RestartEnd) -> Option<Snapshot> {
    for _ in 0..2 {
        match prefix_matches(end) {
            Ok(snapshot) => {
                if snapshot.is_none() {
                    rejected(end, "prefix missing or mismatched");
                }
                return snapshot;
            }
            Err(reason) => {
                rejected(end, &reason);
                if reason != "restart prefix changed while being verified" {
                    break;
                }
            }
        }
    }
    None
}

#[cfg(test)]
thread_local! {
    static AFTER_HASH: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// Called on a worker before folding native records; the current resume nonce may be newer.
pub fn validated(
    ends: Vec<RestartEnd>,
    history: &[BindingEvent],
    binding: &SourceBinding,
) -> Result<Vec<VerifiedEnd>, String> {
    let mut checked = Vec::new();
    for mut end in ends {
        if !history
            .iter()
            .any(|event| scope_matches(&end, event, binding))
        {
            rejected(&end, "binding scope mismatch");
        } else if let Some(snapshot) = checked_snapshot(&end) {
            end.source = binding.source.clone();
            checked.push(VerifiedEnd {
                end,
                snapshot: Some(snapshot),
                captured: false,
            });
        }
    }
    checked.sort_by_key(|end| (end.cutoff, end.open_after));
    Ok(checked)
}

#[derive(Clone)]
struct Window {
    tracker: TurnTracker,
    open_after: Option<u64>,
    native_id: Option<String>,
    keys: BTreeSet<UnitKey>,
    last: Option<CapturedRecord>,
    idle: bool,
    prefix: Option<Sha256>,
    through: u64,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            tracker: TurnTracker::starting_at(0),
            open_after: None,
            native_id: None,
            keys: BTreeSet::new(),
            last: None,
            idle: true,
            prefix: Some(Sha256::new()),
            through: 0,
        }
    }
}

pub(super) struct Ended {
    pub source: SourceId,
    pub record: CapturedRecord,
    pub release: BTreeSet<UnitKey>,
}

#[derive(Default)]
pub(super) struct Projection {
    version: Option<(u64, u64)>,
    ends: Vec<VerifiedEnd>,
    applied: HashSet<String>,
    missed: HashSet<String>,
    windows: HashMap<String, Window>,
}

impl Projection {
    fn take(&mut self, source: &SourceId, key: &str, through: u64) -> Option<Ended> {
        for end in &self.ends {
            if same_source(&end.source, source)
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
                && end.cutoff == through
                && end.accepts_prefix(window.prefix.as_ref(), source)
                && window
                    .last
                    .as_ref()
                    .is_some_and(|record| record.end == end.cutoff)
                && window.open_after == Some(end.open_after)
                && window.native_id == end.native_turn_id
        })?;
        let record = window.last.clone()?;
        self.applied.insert(end.end_id.clone());
        let keys = std::mem::take(&mut window.keys);
        window.tracker = TurnTracker::starting_at(0);
        window.open_after = None;
        window.native_id = None;
        window.idle = true;
        let release = keys
            .iter()
            .filter(|key| !self.windows.values().any(|other| other.keys.contains(*key)))
            .cloned()
            .collect();
        Some(Ended {
            source: source.clone(),
            record,
            release,
        })
    }

    pub(super) fn before(
        &mut self,
        (channel_id, provider): (u64, ShadowProvider),
        (source, key): (&SourceId, &str),
        record: &CapturedRecord,
        parsed: Option<&(serde_json::Value, Vec<RecordFact>)>,
    ) -> Option<Ended> {
        let ended = self.take(source, key, record.start);
        let window = self
            .windows
            .entry(key.to_owned())
            .or_insert_with(|| Window {
                tracker: TurnTracker::starting_at(record.start),
                idle: record.start == 0,
                prefix: (record.start == 0).then(Sha256::new),
                through: record.start,
                ..Window::default()
            });
        if window.through != record.start
            || window
                .prefix
                .as_mut()
                .is_some_and(|hash| !hash_record(hash, record))
        {
            window.prefix = None;
        }
        window.through = record.end;
        if let Some((value, facts)) = parsed {
            let row = row_key(value);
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
                        window.open_after = None;
                        window.native_id = None;
                        window.keys.clear();
                        window.idle = true;
                    }
                    TurnEvent::None if matches!(fact, RecordFact::Idle(_)) => {
                        window.open_after = None;
                        window.native_id = None;
                        window.keys.clear();
                        window.idle = true;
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
        ended
    }

    fn tail_before(&self, source: &SourceId, start: u64) -> Option<usize> {
        self.ends.iter().position(|end| {
            same_source(&end.source, source)
                && !end.tail().is_empty()
                && end.cutoff - end.tail().len() as u64 == start
                && !self.missed.contains(&end.end_id)
        })
    }

    pub(super) fn late_delimiter(
        &self,
        source: &SourceId,
        record: &CapturedRecord,
    ) -> Option<(u64, bool)> {
        let end = &self.ends[self.tail_before(source, record.start)?];
        (record.end == end.cutoff.saturating_add(1) && record.line == end.tail())
            .then(|| (end.cutoff, self.applied.contains(&end.end_id)))
    }

    pub(super) fn consume_tail(
        &mut self,
        source: &SourceId,
        key: &str,
        start: u64,
    ) -> Option<(Ended, bool)> {
        let index = self.tail_before(source, start)?;
        if self.applied.contains(&self.ends[index].end_id)
            || self.windows.get(key).map_or(0, |window| window.through) != start
        {
            return None;
        }
        if !self.ends[index].native_current(source) {
            self.ends[index] = self.ends[index].renewed()?;
        }
        let end = &self.ends[index];
        let (channel, provider) = (end.channel, end.provider);
        let cutoff = end.cutoff;
        let line = end.tail().to_vec();
        let value = serde_json::from_slice::<serde_json::Value>(&line).ok();
        if end
            .native_turn_id
            .as_deref()
            .zip(
                value
                    .as_ref()
                    .and_then(|value| value["payload"]["turn_id"].as_str()),
            )
            .is_some_and(|(open, record)| open != record)
        {
            return None;
        }
        let parsed = value.map(|value| {
            let facts = crate::services::tui_o::shadow::identity::classify(provider, &value);
            (value, facts)
        });
        let complete = parsed.is_some();
        let prior = self.windows.get(key).cloned();
        self.before(
            (channel, provider),
            (source, key),
            &CapturedRecord {
                start,
                end: cutoff,
                line,
            },
            parsed.as_ref(),
        );
        if let Some(ended) = self.take(source, key, cutoff) {
            return Some((ended, complete));
        }
        match prior {
            Some(window) => {
                self.windows.insert(key.to_owned(), window);
            }
            None => {
                self.windows.remove(key);
            }
        }
        None
    }

    pub(super) fn through(&mut self, source: &SourceId, through: u64) -> Option<Ended> {
        self.take(source, &source_key(source), through)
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
    deriver.restart_projection().version == Some(version(channel, bindings))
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
    if deriver.restart_projection().version == Some(version) {
        return Ok(());
    }
    let halted = |detail| WriterAlarm::Halted { detail };
    let ends: Vec<_> = writer
        .store()
        .durable_restart_ends()
        .map_err(halted)?
        .into_iter()
        .filter(|end| end.provider == provider)
        .collect();
    if ends.is_empty() {
        deriver.restart_projection().ends.clear();
        deriver.restart_projection().version = Some(version);
        return Ok(());
    }
    let history = bindings.binding_history(channel).map_err(halted)?;
    let cursors: Vec<_> = writer.store().cursors().cloned().collect();
    let checked = tokio::task::spawn_blocking(move || {
        let mut checked = Vec::new();
        for mut end in ends {
            let cursor = cursors
                .iter()
                .find(|cursor| same_source(&cursor.source, &end.source));
            let source = cursor
                .map(|cursor| cursor.source.clone())
                .unwrap_or_else(|| end.source.clone());
            let binding = SourceBinding {
                channel_id: channel,
                provider,
                source,
            };
            if !history
                .iter()
                .any(|event| scope_matches(&end, event, &binding))
            {
                rejected(&end, "binding scope mismatch");
                continue;
            }
            let captured = cursor.is_some_and(|cursor| {
                cursor.captured_through == end.cutoff && cursor.prefix_hash == end.prefix_hash
            });
            end.source = binding.source;
            let snapshot = checked_snapshot(&end);
            checked.push(VerifiedEnd {
                end,
                snapshot,
                captured,
            });
        }
        checked
    })
    .await
    .map_err(|error| halted(error.to_string()))?;
    let projection = deriver.restart_projection();
    projection.ends = checked;
    projection.version = Some(version);
    Ok(())
}

pub(super) fn finish(
    store: &crate::services::tui_o::store::ChannelStore,
    deriver: &mut UnitDeriver,
    owed: &mut impl Owe,
) {
    for cursor in store.cursors() {
        if let Some((record, derived)) = deriver.derive_physical_tail(
            &cursor.source,
            &source_key(&cursor.source),
            cursor.captured_through,
            crate::services::tui_o::shadow::IDENTITY_VERSION,
        ) {
            owed.owe(&cursor.source, &record, derived);
        }
        if let Some(ended) = deriver
            .restart_projection()
            .through(&cursor.source, cursor.captured_through)
        {
            let derived = deriver.end_projection(&ended);
            owed.owe(&ended.source, &ended.record, derived);
        }
    }
}
