//! Adoption of a selected Claude channel that already holds output: O starts at Legacy's cursor, or
//! at the source's end once Legacy stalled behind it. Records Legacy left before it are only reported.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::WriterAlarm;
use super::binding::{BindingEvent, BindingEvents, BindingRecord, BindingTarget};
use super::rotation::bound_source;
use crate::services::tui_o::shadow::capture::{FileMatch, Fingerprint, file_identity, file_match};
use crate::services::tui_o::shadow::identity::{RecordFact, classify};
use crate::services::tui_o::shadow::{ShadowProvider, SourceAnomalyKind, SourceId, UnitKind};
use crate::services::tui_o::store::InitSource;

mod child_debt;
pub(super) use child_debt::ChildDebt;

/// As long as unmapped hooks are refused after the receiver starts, so a live Legacy pass is seen.
const LEGACY_START_WAIT: Duration = Duration::from_secs(60);
const LEGACY_START_POLL: Duration = Duration::from_millis(100);
/// Past sources are reopened and rehashed on every O boot; beyond these that boot is estimated
/// to take over a second per channel.
const PAST_BUDGET_BYTES: u64 = 128 << 20;
const PAST_BUDGET_SOURCES: usize = 64;

/// Legacy's cursor for one tmux session as this process's relay holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegacyCursor {
    Bound {
        path: PathBuf,
        offset: u64,
    },
    /// The pane is live but Legacy holds no Claude cursor for it.
    Unbound,
    /// No live pane, so nothing writes the transcript.
    NoPane,
}

/// What Legacy's relay holds for a channel, read without deciding anything.
pub trait LegacyView: Send + Sync + 'static {
    /// Whether a rehydrate pass has listed tmux in this process, so every live pane has a cursor.
    fn started(&self) -> bool;
    fn cursor(&self, tmux: &str) -> LegacyCursor;
    /// Source lookup used by late adoption, including its locked final recheck.
    fn late_cursor(&self, _tmux: &str) -> Result<LegacyCursor, String> {
        Err("host has no nonblocking late source lookup".into())
    }
    /// Legacy's delivered frontier within `eof`; `None` from a host that keeps no delivery record.
    fn frontier(&self, channel: u64, tmux: &str, eof: u64) -> Option<u64>;
    fn tail_running(&self, tmux: &str) -> bool;
    /// An old run's exact receipt; a current channel frontier cannot stand in for this proof.
    fn historical_frontier(
        &self,
        _binding: &BindingEvent,
        _turn: Option<&LegacyTurnIdentity>,
        _delivery: Option<&LegacyDelivery>,
        _eof: u64,
    ) -> Option<u64> {
        None
    }

    /// What restarts Legacy's own redrive cycle for the channel; unchanged when nothing can say.
    /// A failed observation must not look like a finished run at a child boundary.
    fn session_ended(&self, tmux: &str) -> Result<bool, String> {
        self.late_cursor(tmux)
            .map(|cursor| cursor == LegacyCursor::NoPane)
    }
    fn late_epoch(&self, channel: u64) -> Result<LegacyEpoch, String> {
        Ok(self.epoch(channel))
    }
    fn epoch(&self, _channel: u64) -> LegacyEpoch {
        LegacyEpoch::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyDelivery {
    pub source_path: PathBuf,
    pub execution_nonce: Option<String>,
    pub owner: u64,
    pub generation: i64,
}

pub type LegacyTurnIdentity = (u64, String, Option<String>, Option<u64>, Option<String>);

/// Legacy's redrive episode as this process can read it: its frontier reset, watcher reattaches,
/// and the inflight row's identity (user message, start, tmux, turn start) and turn nonce.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LegacyEpoch {
    pub delivery: Option<LegacyDelivery>,
    pub reset_incarnation: u64,
    pub reconnects: u64,
    pub turn: Option<LegacyTurnIdentity>,
}

/// Waits for Legacy's first rehydrate pass; false once the wait is over without one.
pub async fn legacy_started(legacy: &dyn LegacyView) -> bool {
    let deadline = tokio::time::Instant::now() + LEGACY_START_WAIT;
    while !legacy.started() {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(LEGACY_START_POLL).await;
    }
    true
}

/// Why a pin or its recheck did not take the channel, with the line it is logged as.
#[derive(Debug)]
pub struct Refused {
    pub hold: Hold,
    detail: String,
}

/// What a refusal waits on. A first attempt defers only an open turn; any other refusal is final.
#[derive(Debug, PartialEq, Eq)]
pub enum Hold {
    /// The last turn before Legacy's cursor is open in the file as it was read.
    OpenTurn(ReadVersion),
    /// Legacy's cursor is not yet bound at the end of the current source.
    Cursor { tmux: String, path: PathBuf },
    /// A bind is pending or the log moved; any later log entry may clear it.
    Binding,
    /// Legacy's delivered frontier has not reached the cursor on a record end.
    Delivery {
        read: ReadVersion,
        tmux: String,
        frontier: u64,
    },
    /// A read that may pass later, with nothing cheaper to wait on.
    Retry,
    /// A fenced recheck found a source rotation; its run can remain with Legacy.
    Rotation(Vec<BindingEvent>),
    /// Refused for the rest of this process.
    Final,
}

impl Refused {
    pub(super) fn new(hold: Hold, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self { hold, detail }
    }

    pub(super) fn retry(detail: impl Into<String>) -> Self {
        Self::new(Hold::Retry, detail)
    }

    /// Whether what refused may have changed since; false only while it surely still holds.
    pub fn may_pass(&self, legacy: &dyn LegacyView, channel: u64) -> bool {
        match &self.hold {
            Hold::OpenTurn(read) => read.moved(),
            Hold::Cursor { tmux, path } => match legacy.cursor(tmux) {
                LegacyCursor::Bound { path: at, offset } => {
                    at == *path && len_of(path).is_ok_and(|len| len == offset)
                }
                LegacyCursor::Unbound => false,
                LegacyCursor::NoPane => true,
            },
            Hold::Binding => false,
            Hold::Delivery {
                read,
                tmux,
                frontier,
            } => read.moved() || legacy.frontier(channel, tmux, read.len) != Some(*frontier),
            Hold::Retry | Hold::Final | Hold::Rotation(_) => true,
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl From<Refused> for String {
    fn from(refused: Refused) -> Self {
        refused.detail
    }
}

/// A source file as one read opened it: identity, length and modification time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadVersion {
    path: PathBuf,
    identity: (u64, u64),
    len: u64,
    modified: Option<SystemTime>,
}

impl ReadVersion {
    /// The file at `path` as it stands now.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            path: path.to_path_buf(),
            identity: file_identity(&meta),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    fn moved(&self) -> bool {
        Self::of(&self.path).as_ref() != Some(self)
    }
}

/// Whether `later` supersedes `pending` as the writer drops it, never to resolve it: a hook on the
/// pane adopting another session, a later Pending, or a prompt of its own session it outlived.
pub(crate) fn supersedes(pending: &BindingEvent, later: &BindingEvent) -> bool {
    let same_pane = later.tmux_session == pending.tmux_session;
    let claude = later.provider == ShadowProvider::Claude;
    let BindingRecord::Bound {
        old, new, evidence, ..
    } = &later.record
    else {
        return false;
    };
    if later.seq <= pending.seq || !same_pane || !claude {
        return false;
    }
    let source = match new {
        BindingTarget::Pending { .. } => return true,
        BindingTarget::Source(source) => source,
    };
    let moved = old
        .as_ref()
        .is_none_or(|old| old.session_id != source.session_id);
    // The writer's own fold judged the prompt reclaim; O follows that one judgment.
    let reclaims = evidence.reclaims;
    !evidence.hook_event.is_empty() && (moved || reclaims)
}

/// The sources a binding log names: every bound one in seq order, and those only named as an old
/// or parent source. A bind still pending refuses the log; a superseded one does not.
pub fn logged(events: &[BindingEvent]) -> Result<(Vec<&SourceId>, Vec<&SourceId>), Refused> {
    let (mut bound, mut named, mut pending) = (Vec::new(), Vec::new(), Vec::<&BindingEvent>::new());
    for event in events {
        match &event.record {
            BindingRecord::Bound {
                old,
                new,
                parent_hint,
                ..
            } => {
                named.extend(old.iter().chain(parent_hint));
                match new {
                    BindingTarget::Source(source) => {
                        pending.retain(|waiting| !supersedes(waiting, event));
                        bound.push(source);
                    }
                    BindingTarget::Pending { .. } => {
                        pending.retain(|waiting| !supersedes(waiting, event));
                        pending.push(event);
                    }
                }
            }
            BindingRecord::Resolved {
                resolves_seq,
                source,
            } => {
                pending.retain(|waiting| waiting.seq != *resolves_seq);
                bound.push(source);
            }
            BindingRecord::Rejected { closes, .. } => {
                pending.retain(|waiting| Some(waiting.seq) != *closes);
            }
        }
    }
    if let Some(seq) = pending.iter().map(|waiting| waiting.seq).min() {
        return Err(Refused::new(
            Hold::Binding,
            format!("bind {seq} is still pending"),
        ));
    }
    if bound.is_empty() {
        return Err(Refused::new(Hold::Final, "no source is bound"));
    }
    named.retain(|source| !bound.contains(source));
    Ok((bound, named))
}

/// Whether a source the channel's log binds already holds bytes; an unreadable log says no, and
/// the empty-channel checks then refuse it.
pub fn holds_output<B: BindingEvents>(bindings: &B, channel: u64) -> bool {
    let Ok(events) = bindings.binding_events_since(channel, 0) else {
        return false;
    };
    let Ok((bound, _)) = logged(&events) else {
        return false;
    };
    let len = |source: &&SourceId| std::fs::metadata(&source.path).map_or(0, |meta| meta.len());
    bound.iter().any(|source| len(source) > 0)
}

/// A source as first read: its init starts at `len`, over bytes hashing to `hash`.
#[derive(Clone, Debug)]
pub(super) struct Pinned {
    source: SourceId,
    /// The file's identity as this read opened it; `source` may keep a dev a reboot renumbered.
    live: (u64, u64),
    len: u64,
    modified: Option<SystemTime>,
    hash: String,
}

impl Pinned {
    /// A stat only: the same file, the same length and the same modification time.
    pub(super) fn unchanged(&self) -> Result<(), String> {
        let path = self.source.path.display();
        let meta = std::fs::metadata(&self.source.path);
        let meta = meta.map_err(|error| format!("source {path}: {error}"))?;
        if file_identity(&meta) != self.live {
            return Err(format!("source {path} was replaced"));
        }
        if meta.len() != self.len {
            return Err(format!("source {path} length moved off {}", self.len));
        }
        if meta.modified().ok() != self.modified {
            return Err(format!("source {path} mtime moved"));
        }
        Ok(())
    }

    fn version(&self) -> ReadVersion {
        ReadVersion {
            path: self.source.path.clone(),
            identity: self.live,
            len: self.len,
            modified: self.modified,
        }
    }

    pub(super) fn init(&self) -> InitSource {
        InitSource {
            source_id: self.source.clone(),
            delivery_start: self.len,
            prefix_hash: self.hash.clone(),
        }
    }
}

/// The records before the cursor as they bear on Legacy's delivered frontier: whether output
/// follows the last turn end, and the first record past the frontier that is not quiet.
struct Turns {
    frontier: u64,
    closed_at: u64,
    open: bool,
    /// Whether the frontier is 0 or ends a record.
    frontier_on_line: bool,
    undelivered: Option<u64>,
}

/// What neither Legacy nor O posts: turn ends and the TUI's own bookkeeping. Anything else
/// may post or start a turn.
pub(super) fn quiet(record: &Value) -> bool {
    let field = |value: &Value, key| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let attachment = record.get("attachment").unwrap_or(&Value::Null);
    match field(record, "type").as_deref() {
        Some("last-prompt" | "ai-title" | "mode" | "permission-mode") => true,
        Some("atis-latch" | "cost-state" | "file-history-snapshot") => true,
        Some("system") => matches!(
            field(record, "subtype").as_deref(),
            Some("stop_hook_summary" | "turn_duration" | "informational")
        ),
        Some("attachment") => field(attachment, "type").as_deref() == Some("hook_success"),
        _ => false,
    }
}

impl Turns {
    fn new(frontier: u64) -> Self {
        Self {
            frontier,
            closed_at: 0,
            open: false,
            frontier_on_line: frontier == 0,
            undelivered: None,
        }
    }

    fn record(&mut self, line: &[u8], start: u64, end: u64) {
        self.frontier_on_line |= end == self.frontier;
        if line.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        let record: Option<Value> = serde_json::from_slice(line).ok();
        let facts = record.as_ref().map(|r| classify(ShadowProvider::Claude, r));
        let facts = facts.unwrap_or_default();
        if facts.iter().any(|fact| matches!(fact, RecordFact::Idle(_))) {
            (self.closed_at, self.open) = (end, false);
        } else if facts
            .iter()
            .any(|fact| !matches!(fact, RecordFact::Unit(_, UnitKind::Recap, _)))
            || record.is_none()
        {
            // An unreadable record after the last turn end may hold output.
            self.open = true;
        }
        if start < self.frontier {
            return;
        }
        let opens =
            |fact: &RecordFact| matches!(fact, RecordFact::Prompt(..) | RecordFact::TurnStart(_));
        let posts = facts
            .iter()
            .any(|fact| !opens(fact) && !matches!(fact, RecordFact::Idle(_)));
        let user = record.as_ref().and_then(|r| r.get("type")) == Some(&Value::from("user"));
        let prompts = user || facts.iter().any(opens);
        if !posts && !prompts && record.as_ref().is_some_and(quiet) {
            return;
        }
        self.undelivered.get_or_insert(start);
    }
}

/// Why a read of `0..len` failed: the file did not end at `len` as a record end, or anything else.
enum Unread {
    Short(String),
    Other(String),
}

pub(super) fn at_end(source: &SourceId, version: &ReadVersion) -> Result<Pinned, String> {
    match read(source, version.len, None) {
        Ok(pinned) if pinned.version() == *version => Ok(pinned),
        Ok(_) => Err("the rollout changed after the stall".into()),
        Err(Unread::Short(detail) | Unread::Other(detail)) => Err(detail),
    }
}

/// Reads `0..len` of `source` once: its hash, and for the current source its turns.
fn read(source: &SourceId, len: u64, turns: Option<&mut Turns>) -> Result<Pinned, Unread> {
    let path = source.path.display();
    let io = |error: std::io::Error| Unread::Other(format!("source {path}: {error}"));
    let file = File::open(&source.path).map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    let live = file_identity(&meta);
    if file_match(source, live) == FileMatch::Other {
        return Err(Unread::Other(format!("source {path} was replaced")));
    }
    if meta.len() != len {
        let held = meta.len();
        return Err(Unread::Short(format!(
            "source {path} holds {held} bytes, not {len}"
        )));
    }
    let (mut hasher, mut reader) = (Sha256::new(), BufReader::new(file.take(len)));
    let (mut at, mut line, mut turns) = (0, Vec::new(), turns);
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line).map_err(io)?;
        if read == 0 {
            break;
        }
        hasher.update(&line);
        let start = at;
        at += read as u64;
        if line.last() != Some(&b'\n') {
            return Err(Unread::Short(format!(
                "source {path} ends inside a line at {at}"
            )));
        }
        if let Some(turns) = turns.as_deref_mut() {
            turns.record(&line, start, at);
        }
    }
    if at != len {
        return Err(Unread::Other(format!(
            "source {path} ended at {at} while read to {len}"
        )));
    }
    Ok(Pinned {
        source: source.clone(),
        live,
        len,
        modified: meta.modified().ok(),
        hash: hex::encode(hasher.finalize()),
    })
}

/// Every source a channel's init would name, pinned outside the adoption lock.
#[derive(Debug)]
pub struct Snapshot {
    seq: u64,
    tmux: String,
    /// Legacy's cursor on the current source when the pin read it.
    #[cfg(test)]
    cursor: Option<u64>,
    /// The current source first, then the ones bound before it.
    pinned: Vec<Pinned>,
    named: Vec<SourceId>,
    /// The first record past Legacy's delivered frontier that is not quiet.
    undelivered: Option<u64>,
    frontier: u64,
    /// The nonblocking cursor observation a late pin must still hold at publication.
    late: Option<LegacyCursor>,
    skipped: Option<Range<u64>>,
}

/// Where a pin starts the current source.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// At Legacy's cursor, which must be the source's end.
    Cursor,
    /// At the source's end, with Legacy's cursor bound on it at or before that end.
    End,
    /// As `End` for a session that ended with no inflight turn, whose last turn may never close.
    Cleared,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PinMode {
    Standard,
    LateSettled,
    LateClearing,
}

/// Pins every source the channel's `events` bind; the current one starts at Legacy's cursor, after
/// a closed turn and with Legacy's delivered frontier on a record at or before it.
pub fn pin(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
) -> Result<Snapshot, Refused> {
    pin_at(legacy, events, channel, At::Cursor)
}

pub fn pin_late(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
) -> Result<Snapshot, Refused> {
    pin_late_mode(legacy, events, channel, At::Cursor, PinMode::LateSettled)
}

pub(super) fn pin_late_clearing(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
    at: At,
) -> Result<Snapshot, Refused> {
    pin_late_mode(legacy, events, channel, at, PinMode::LateClearing)
}

fn pin_late_mode(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
    at: At,
    mode: PinMode,
) -> Result<Snapshot, Refused> {
    pin_at_mode(legacy, events, channel, at, mode).map_err(|refused| match &refused.hold {
        Hold::Cursor { .. } | Hold::OpenTurn(_) | Hold::Delivery { .. } => {
            Refused::retry(refused.to_string())
        }
        _ => refused,
    })
}

pub(super) enum PrelaunchPin {
    Readable(Snapshot),
    Missing(Box<MissingPrelaunch>),
}

pub(super) struct MissingPrelaunch {
    binding: BindingEvent,
    end: Option<String>,
    seq: u64,
    past: Vec<Pinned>,
    named: Vec<SourceId>,
}

pub(super) use crate::services::tui_o::cutover::claude_thread::empty_pending;

pub(super) fn dead_pending(event: &BindingEvent, ended: impl FnOnce(&str) -> bool) -> bool {
    matches!(&event.record, BindingRecord::Bound {
        new: BindingTarget::Pending { payload_session_id, payload_transcript_path },
        ..
    } if !payload_session_id.is_empty()
        && empty_pending(payload_transcript_path)
        && ended(payload_session_id))
}

pub(super) fn missing_source(source: &SourceId) -> bool {
    matches!(
        Fingerprint::path(source),
        Err((SourceAnomalyKind::Missing, _))
    )
}

pub(super) fn prelaunch_needs_absence(events: &[BindingEvent]) -> bool {
    let has_missing = |event: &BindingEvent| {
        bound_source(event).is_some_and(missing_source)
            || matches!(&event.record, BindingRecord::Bound {
                new: BindingTarget::Pending { payload_transcript_path, .. }, ..
            } if empty_pending(payload_transcript_path))
    };
    match logged(events) {
        Ok((bound, _)) => bound.last().is_some_and(|source| missing_source(source)),
        Err(refused) => refused.hold == Hold::Binding && events.iter().any(has_missing),
    }
}

pub(super) fn prelaunch_ended(
    legacy: &dyn LegacyView,
    event: &BindingEvent,
    native: &str,
    absent_nonce: Option<&str>,
    frontier: Option<&BindingEvent>,
) -> bool {
    use crate::services::tui_o::cutover::claude_thread::{
        matches_prelaunch_source, superseded_before_binding,
    };
    event.provider == ShadowProvider::Claude
        && !event.tmux_session.is_empty()
        && legacy
            .late_epoch(event.channel_id)
            .is_ok_and(|epoch| epoch.delivery.is_none() && epoch.turn.is_none())
        && !legacy.tail_running(&event.tmux_session)
        && (legacy.session_ended(&event.tmux_session) == Ok(true)
            || absent_nonce.is_some_and(|nonce| {
                (nonce == event.execution_nonce && matches_prelaunch_source(event, native))
                    || (frontier == Some(event)
                        && bound_source(event).is_some_and(|source| {
                            superseded_before_binding(event, source, nonce, None)
                        }))
            }))
}

pub(super) fn pin_for_prelaunch(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
    at: At,
    absent_nonce: Option<String>,
) -> Result<PrelaunchPin, Refused> {
    let (bound, named) = logged(events)?;
    let current = *bound
        .last()
        .ok_or_else(|| Refused::retry("no source is bound"))?;
    if !missing_source(current) {
        let pinned = match at {
            At::Cleared => pin_at(legacy, events, channel, at),
            _ => pin_late_clearing(legacy, events, channel, at),
        };
        return pinned.map(PrelaunchPin::Readable);
    }
    let binding = events
        .iter()
        .rev()
        .find(|event| event.channel_id == channel && bound_source(event) == Some(current))
        .ok_or_else(|| Refused::retry("no event binds the missing source"))?;
    if !prelaunch_ended(
        legacy,
        binding,
        &current.session_id,
        absent_nonce.as_deref(),
        events.last(),
    ) {
        let path = current.path.display();
        return Err(Refused::retry(format!(
            "source {path} is missing but its producer or delivery has not settled"
        )));
    }
    verify_named(named.iter().copied())?;
    Ok(PrelaunchPin::Missing(Box::new(MissingPrelaunch {
        binding: binding.clone(),
        end: absent_nonce,
        seq: events.last().map_or(0, |event| event.seq),
        past: pin_past(&bound)?,
        named: named.into_iter().cloned().collect(),
    })))
}

impl PrelaunchPin {
    pub(super) fn recheck<B: BindingEvents>(
        &self,
        legacy: &dyn LegacyView,
        bindings: &B,
        channel: u64,
    ) -> Result<Vec<InitSource>, Refused> {
        let missing = match self {
            Self::Readable(snapshot) => return snapshot.recheck(legacy, bindings, channel),
            Self::Missing(missing) => missing,
        };
        let events = bindings
            .binding_events_since(channel, 0)
            .map(super::renumbered::first_named)
            .map_err(|error| Refused::retry(format!("binding log: {error}")))?;
        if events.last().map_or(0, |event| event.seq) != missing.seq
            || !events.contains(&missing.binding)
        {
            return Err(Refused::new(
                Hold::Binding,
                "the missing source binding changed",
            ));
        }
        let source = bound_source(&missing.binding)
            .ok_or_else(|| Refused::retry("missing source is no longer bound"))?;
        if !missing_source(source)
            || !prelaunch_ended(
                legacy,
                &missing.binding,
                &source.session_id,
                missing.end.as_deref(),
                events.last(),
            )
        {
            return Err(Refused::retry(
                "the missing source or its settlement changed",
            ));
        }
        verify_named(&missing.named)?;
        for pinned in &missing.past {
            pinned.unchanged().map_err(Refused::retry)?;
        }
        Ok(missing.past.iter().map(Pinned::init).collect())
    }

    pub(super) fn log_skipped(&self, channel: u64) {
        if let Self::Readable(snapshot) = self {
            snapshot.log_skipped(channel);
        }
    }
}

/// As `pin`, starting the current source where `at` says. The frontier is checked before the turn,
/// so an open turn either pin reports already has a frontier on a record within its start.
pub fn pin_at(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
    at: At,
) -> Result<Snapshot, Refused> {
    pin_at_mode(legacy, events, channel, at, PinMode::Standard)
}

fn pin_at_mode(
    legacy: &dyn LegacyView,
    events: &[BindingEvent],
    channel: u64,
    at: At,
    mode: PinMode,
) -> Result<Snapshot, Refused> {
    #[cfg(any(test, feature = "test-support"))]
    super::activation::test_hook::run(channel, super::activation::test_hook::Step::Snapshot)
        .map_err(Refused::retry)?;
    let (bound, named) = logged(events)?;
    let seq = events.last().map_or(0, |event| event.seq);
    let current = bound
        .last()
        .copied()
        .ok_or(Refused::new(Hold::Final, "no source is bound"))?;
    let tmux = events
        .iter()
        .rev()
        .find(|event| event_binds(event, current))
        .map(|event| event.tmux_session.clone())
        .ok_or(Refused::retry("no event binds the current source"))?;
    let waiting = |detail: String| {
        let (tmux, path) = (tmux.clone(), current.path.clone());
        Refused::new(Hold::Cursor { tmux, path }, detail)
    };
    let late = mode != PinMode::Standard;
    let observed = if late {
        legacy.late_cursor(&tmux).map_err(Refused::retry)?
    } else {
        legacy.cursor(&tmux)
    };
    let origin = late.then(|| observed.clone());
    let cursor = match observed {
        LegacyCursor::Bound { path, offset } if path == current.path => Some(offset),
        LegacyCursor::Bound { path, .. } => {
            return Err(waiting(format!("Legacy reads {} instead", path.display())));
        }
        LegacyCursor::Unbound => return Err(waiting("legacy cursor not established".into())),
        LegacyCursor::NoPane => None,
    };
    let start = match (at, cursor) {
        (At::Cursor, Some(offset)) => offset,
        (At::Cursor, None) => len_of(&current.path).map_err(Refused::retry)?,
        (At::End | At::Cleared, cursor) => {
            let end = len_of(&current.path).map_err(Refused::retry)?;
            if cursor.is_some_and(|offset| offset > end) {
                return Err(waiting(format!("Legacy's cursor is past {end}")));
            }
            end
        }
    };
    let unread = |error| match error {
        Unread::Short(detail) => waiting(detail),
        Unread::Other(detail) => Refused::retry(detail),
    };
    let recorded = (at != At::Cleared)
        .then(|| legacy.frontier(channel, &tmux, start))
        .flatten();
    let skipped = (mode == PinMode::LateClearing && recorded != Some(start))
        .then(|| recorded.unwrap_or_default().min(start)..start);
    let cleared = at == At::Cleared || (at == At::Cursor && cursor.is_none() && skipped.is_some());
    let (head, undelivered, frontier) = if cleared {
        (read(current, start, None).map_err(unread)?, None, start)
    } else {
        if mode == PinMode::LateSettled && recorded != Some(start) {
            return Err(Refused::retry(format!(
                "Legacy frontier {recorded:?} does not cover EOF {start}"
            )));
        }
        let not_authority =
            || Refused::new(Hold::Final, "the delivery record is not authoritative");
        let frontier = skipped.as_ref().map(|r| r.start).or(recorded);
        let frontier = frontier.ok_or_else(not_authority)?;
        let mut turns = Turns::new(frontier);
        let head = read(current, start, Some(&mut turns)).map_err(unread)?;
        let open = || {
            let detail = format!("a turn after {} is still open", turns.closed_at);
            Refused::new(Hold::OpenTurn(head.version()), detail)
        };
        if !turns.frontier_on_line || frontier > start {
            let (read, tmux) = (head.version(), tmux.clone());
            let detail = format!("frontier {frontier} ends no record within ..={start}");
            let hold = Hold::Delivery {
                read,
                tmux,
                frontier,
            };
            return Err(Refused::new(hold, detail));
        }
        if turns.open {
            return Err(open());
        }
        if at == At::Cursor && skipped.is_some() {
            turns.undelivered = None;
        }
        if late && at == At::Cursor && turns.undelivered.is_some() {
            return Err(Refused::retry("Legacy still owes records before O's start"));
        }
        (head, turns.undelivered, frontier)
    };
    let mut pinned = vec![head];
    pinned.extend(pin_past(&bound)?);
    verify_named(named.iter().copied())?;
    Ok(Snapshot {
        seq,
        tmux,
        #[cfg(test)]
        cursor,
        pinned,
        named: named.into_iter().cloned().collect(),
        undelivered,
        frontier,
        late: origin,
        skipped,
    })
}

fn pin_past(bound: &[&SourceId]) -> Result<Vec<Pinned>, Refused> {
    let mut pinned = Vec::new();
    let mut total = 0;
    for source in past_of(bound).into_iter().take(PAST_BUDGET_SOURCES) {
        let len = match std::fs::metadata(&source.path) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                let detail = format!("source {}: {error}", source.path.display());
                return Err(Refused::retry(detail));
            }
        };
        total += len;
        if total > PAST_BUDGET_BYTES {
            break;
        }
        match read(source, len, None) {
            Ok(read) => pinned.push(read),
            Err(Unread::Short(detail) | Unread::Other(detail)) => {
                return Err(Refused::retry(detail));
            }
        }
    }
    Ok(pinned)
}

fn verify_named<'a>(sources: impl IntoIterator<Item = &'a SourceId>) -> Result<(), Refused> {
    for source in sources {
        let still = super::activation::still_empty(source);
        still.map_err(|detail| Refused::new(Hold::Final, detail))?;
    }
    Ok(())
}

/// The sources bound before the current one, newest first and each once.
fn past_of<'a>(bound: &[&'a SourceId]) -> Vec<&'a SourceId> {
    let Some(&current) = bound.last() else {
        return Vec::new();
    };
    let mut past: Vec<&SourceId> = Vec::new();
    for &source in bound.iter().rev() {
        if source != current && !past.contains(&source) {
            past.push(source);
        }
    }
    past
}

/// A source other than `current` that the log bound after `seq`, with the seq binding it; Legacy
/// may still owe output from it, read while it was current.
pub fn rotated<'a>(
    events: &'a [BindingEvent],
    seq: u64,
    current: &SourceId,
) -> Option<(&'a SourceId, u64)> {
    let bound = |event: &'a BindingEvent| match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(source),
            ..
        }
        | BindingRecord::Resolved { source, .. } => Some(source),
        _ => None,
    };
    let mut later = (events.iter().filter(|event| event.seq > seq))
        .filter_map(|event| bound(event).map(|source| (source, event.seq)));
    later.find(|(source, _)| *source != current)
}

/// The source a binding log binds now and its tmux session; none while the log refuses.
pub fn current(events: &[BindingEvent]) -> Option<(SourceId, String)> {
    let current = *logged(events).ok()?.0.last()?;
    let event = events
        .iter()
        .rev()
        .find(|event| event_binds(event, current))?;
    Some((current.clone(), event.tmux_session.clone()))
}

fn event_binds(event: &BindingEvent, source: &SourceId) -> bool {
    match &event.record {
        BindingRecord::Bound {
            new: BindingTarget::Source(bound),
            ..
        }
        | BindingRecord::Resolved { source: bound, .. } => bound == source,
        _ => false,
    }
}

fn len_of(path: &Path) -> Result<u64, String> {
    let meta =
        std::fs::metadata(path).map_err(|error| format!("source {}: {error}", path.display()));
    Ok(meta?.len())
}

impl Snapshot {
    /// Rechecked under the adoption lock with stats only: the log, every pinned source and the
    /// running Legacy tails are as pinned. Returns the init's sources.
    pub fn recheck<B: BindingEvents>(
        &self,
        legacy: &dyn LegacyView,
        bindings: &B,
        channel: u64,
    ) -> Result<Vec<InitSource>, Refused> {
        self.recheck_sources(legacy, bindings, channel, false)
    }

    /// The same source checks after the stall, allowing only a stale running tail.
    pub fn recheck_past_stall<B: BindingEvents>(
        &self,
        legacy: &dyn LegacyView,
        bindings: &B,
        channel: u64,
    ) -> Result<Vec<InitSource>, Refused> {
        self.recheck_sources(legacy, bindings, channel, true)
    }

    fn recheck_sources<B: BindingEvents>(
        &self,
        legacy: &dyn LegacyView,
        bindings: &B,
        channel: u64,
        past_stall: bool,
    ) -> Result<Vec<InitSource>, Refused> {
        let events = bindings.binding_events_since(channel, 0);
        let events = events.map_err(|error| Refused::retry(format!("binding log: {error}")))?;
        if events.last().map_or(0, |event| event.seq) != self.seq {
            let detail = format!("the binding log moved past seq {}", self.seq);
            return Err(Refused::new(Hold::Binding, detail));
        }
        let (current, past) = self
            .pinned
            .split_first()
            .ok_or(Refused::retry("nothing is pinned"))?;
        current.unchanged().map_err(Refused::retry)?;
        if let Some(expected) = self.late.as_ref() {
            let observed = legacy.late_cursor(&self.tmux).map_err(Refused::retry)?;
            if &observed != expected
                || (self.skipped.is_none()
                    && legacy.frontier(channel, &self.tmux, current.len) != Some(current.len))
            {
                return Err(Refused::retry(
                    "Legacy cursor or frontier changed after late pin",
                ));
            }
        }
        if !past_stall && legacy.tail_running(&self.tmux) {
            return Err(Refused::retry("a Legacy response tail is running"));
        }
        for pinned in past {
            pinned.unchanged().map_err(Refused::retry)?;
        }
        verify_named(&self.named)?;
        Ok(self.pinned.iter().map(Pinned::init).collect())
    }

    /// Where O starts on the current source.
    pub fn start(&self) -> u64 {
        self.pinned.first().map_or(0, |pinned| pinned.len)
    }

    pub(super) fn skipped(&self) -> Option<&Range<u64>> {
        self.skipped.as_ref()
    }

    pub(super) fn log_skipped(&self, channel: u64) {
        if let Some(skipped) = self.skipped() {
            tracing::info!(
                channel,
                from = skipped.start,
                to = skipped.end,
                "[tui_o] late adoption skipped Legacy transcript bytes"
            );
        }
    }

    /// Why an adoption must wait: a record past Legacy's frontier that Legacy may still send.
    pub fn owed(&self) -> Option<Refused> {
        let current = self.pinned.first()?;
        let from = self.undelivered?;
        let (read, tmux, frontier) = (current.version(), self.tmux.clone(), self.frontier);
        let detail = format!("a record at {from} is past frontier {frontier}");
        let hold = Hold::Delivery {
            read,
            tmux,
            frontier,
        };
        Some(Refused::new(hold, detail))
    }

    /// The records Legacy left undelivered before O's start; neither writer posts them.
    pub fn abandoned(&self) -> Option<WriterAlarm> {
        let current = self.pinned.first()?;
        Some(WriterAlarm::Abandoned {
            source: current.source.clone(),
            from: self.undelivered?,
            to: current.len,
        })
    }

    /// Whether the current source and Legacy's cursor and frontier still read as this pin saw them.
    #[cfg(test)]
    pub fn unchanged(&self, legacy: &dyn LegacyView, channel: u64) -> bool {
        let Some(current) = self.pinned.first() else {
            return false;
        };
        let cursor = match legacy.cursor(&self.tmux) {
            LegacyCursor::Bound { path, offset } if path == current.source.path => Some(offset),
            LegacyCursor::NoPane => None,
            _ => return false,
        };
        let frontier = legacy.frontier(channel, &self.tmux, current.len);
        ReadVersion::of(&current.source.path).as_ref() == Some(&current.version())
            && cursor == self.cursor
            && frontier == Some(self.frontier)
    }
}

/// Fails closed at once: Legacy has started but holds no cursor.
#[cfg(any(test, feature = "test-support"))]
pub struct NoLegacy;

#[cfg(any(test, feature = "test-support"))]
impl LegacyView for NoLegacy {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, _: &str) -> LegacyCursor {
        LegacyCursor::Unbound
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        None
    }

    fn tail_running(&self, _: &str) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "adoption_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "adoption_terminal_tests.rs"]
mod terminal_tests;
