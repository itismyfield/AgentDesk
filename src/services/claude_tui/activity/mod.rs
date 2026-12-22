//! Source-scoped observation only. Input, queue, stop and close owners retain every effect.
mod background;
pub mod events;
pub mod processes;
pub use background::{Background, Child, ChildCompletion, child_description};
mod hooks;
mod poll;
mod source;
mod tools;
mod transcript;

use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::session_host::{self, TmuxSourceAuthority};
use chrono::{DateTime, Utc};
pub(super) use hooks::observe_hook;
#[cfg(any(test, feature = "test-support"))]
pub use hooks::{
    bind_source_for_tests, deliver_hook_for_tests, deliver_hook_payload_for_tests,
    deliver_hook_with_context_for_tests,
};
#[cfg(unix)]
pub use source::RecordedBinding;
use source::{Source, Stamp};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard},
};
use transcript::{Frame, Turn};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreground {
    Unknown,
    Submitted,
    Generating,
    Tool,
    Idle,
}
#[derive(Default, Clone, PartialEq, Eq)]
struct Entry {
    revision: u64,
    turn: Option<Turn>,
    stamp: Option<Stamp>,
    tools: tools::Tools,
    continuation: u64,
    prompted: Option<Turn>,
    stopped_prompt: Option<(String, DateTime<Utc>)>,
    high_water: u64,
    tainted: bool,
    frame: Option<Frame>,
}
impl Entry {
    fn stop_prompt(&mut self, id: Option<&str>, at: DateTime<Utc>) {
        if let Some(id) = id
            && self
                .stopped_prompt
                .as_ref()
                .is_none_or(|(_, seen)| at >= *seen)
        {
            self.stopped_prompt = Some((id.to_owned(), at));
        }
    }
}
#[derive(Default)]
struct Ledger {
    entries: HashMap<Source, Entry>,
    pending_prompts: HashMap<String, hooks::Prompt>,
}
static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Default::default);
fn ledger() -> MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|e| e.into_inner())
}
const SOURCE_LIMIT: usize = 256;
fn entry<'a>(entries: &'a mut HashMap<Source, Entry>, source: &Source) -> Option<&'a mut Entry> {
    entries.retain(|old, _| old.session != source.session || old == source);
    if entries.len() >= SOURCE_LIMIT && !entries.contains_key(source) {
        // A fully replayed terminal can be rebuilt from the pinned file before accepting any Pre.
        entries.retain(|key, entry| {
            entry.frame.as_ref().is_none_or(|frame| {
                !frame.caught_up()
                    || frame.terminal == 0
                    || frame.children.state(key) != Background::Clear
            })
        });
        if entries.len() >= SOURCE_LIMIT {
            return None;
        }
    }
    Some(entries.entry(source.clone()).or_default())
}
fn fold(
    entry: &mut Entry,
    pending: &mut HashMap<String, hooks::Prompt>,
    source: &Source,
    frame: &Frame,
) {
    let mut frame = frame.clone();
    if let Some(previous) = &entry.frame {
        frame.children.merge(&previous.children);
    }
    if frame.stamp.len < entry.high_water
        || entry
            .stamp
            .as_ref()
            .is_some_and(|old| old.len == frame.stamp.len && old.modified != frame.stamp.modified)
    {
        entry.tainted = true;
    }
    entry.high_water = entry.high_water.max(frame.stamp.len);
    entry.turn = frame.turn.clone();
    entry.stamp = Some(frame.stamp.clone());
    entry.tools.reconcile(&frame);
    if frame.caught_up()
        && let Some(turn) = &frame.turn
        && pending
            .get(&source.session)
            .is_some_and(|hook| hook.matches(source, turn.at, turn.prompt.as_deref()))
    {
        if let Some(stop) = pending.remove(&source.session).filter(|hook| hook.stopped) {
            entry.prompted = None;
            entry.stop_prompt(turn.prompt.as_deref(), stop.at);
        } else if !entry.tainted
            && frame.terminal == 0
            && !entry
                .stopped_prompt
                .as_ref()
                .is_some_and(|(id, _)| turn.prompt.as_ref() == Some(id))
        {
            entry.prompted = Some(turn.clone());
        }
    }
    entry.frame = Some(frame);
}
fn read_source(source: &Source) -> Option<Frame> {
    let previous = ledger()
        .entries
        .get(source)
        .and_then(|entry| entry.frame.clone());
    let mut frame = transcript::read(source, previous)?;
    frame.children.refresh(source);
    Some(frame)
}
fn installable(entry: &Entry, source: &Source, frame: &Frame) -> bool {
    source.stamp().as_ref() == Some(&frame.stamp)
        && entry
            .frame
            .as_ref()
            .is_none_or(|old| old.through <= frame.through)
}
fn foreground(
    entry: &Entry,
    frame: &Frame,
    now: DateTime<Utc>,
    tool_active: bool,
    prompted: bool,
) -> Foreground {
    if entry.tainted || !frame.caught_up() || entry.tools.uncertain() {
        return Foreground::Unknown;
    }
    let Some(turn) = &frame.turn else {
        return Foreground::Unknown;
    };
    if frame.stamp.len <= entry.continuation {
        return Foreground::Unknown;
    }
    if frame.terminal > turn.floor && frame.terminal > entry.continuation {
        return Foreground::Idle;
    }
    if tool_active {
        return Foreground::Tool;
    }
    if prompted {
        return Foreground::Generating;
    }
    if let Some((offset, at)) = frame.progress
        && offset > entry.continuation
        && now >= at
        && now - at < chrono::Duration::seconds(2)
    {
        return Foreground::Generating;
    }
    if frame.uses.is_empty()
        && frame.progress.is_none()
        && now >= turn.at
        && now - turn.at < tools::TOOL_LEASE
    {
        return Foreground::Submitted;
    }
    Foreground::Unknown
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub foreground: Foreground,
    pub background: Background,
    pub children: Vec<Child>,
    source: Option<Source>,
    turn: Option<Turn>,
    revision: u64,
    stamp: Option<Stamp>,
    expires: Option<DateTime<Utc>>,
    terminal: u64,
    stop_closed: bool,
    release_stop: Option<(std::ops::Range<u64>, DateTime<Utc>)>,
}
impl Snapshot {
    fn unknown() -> Self {
        Self {
            foreground: Foreground::Unknown,
            background: Background::Unknown,
            children: Vec::new(),
            source: None,
            turn: None,
            revision: 0,
            stamp: None,
            expires: None,
            terminal: 0,
            stop_closed: false,
            release_stop: None,
        }
    }
    /// Presence checks the same source and collector revision after the bounded read.
    pub fn current(&self) -> bool {
        let Some(source) = &self.source else {
            return false;
        };
        if self
            .expires
            .is_some_and(|until| clock(&source.session) >= until)
        {
            return false;
        }
        if Source::current(&source.session).as_ref() != Some(source)
            || source.stamp() != self.stamp
            || !self.release_stop_current()
        {
            return false;
        }
        ledger()
            .entries
            .get(source)
            .is_some_and(|entry| entry.revision == self.revision && entry.turn == self.turn)
    }

    /// The foreground for an expiry that already proved hours of silence: Claude writes no
    /// `turn_duration` for a short turn, so its clean Stop summary is the only end on record.
    #[cfg(unix)]
    pub(crate) fn expiry_foreground(&self) -> Foreground {
        match self.stop_closed {
            true => Foreground::Idle,
            false => self.foreground,
        }
    }

    #[cfg(unix)]
    pub(crate) fn idle_turn_started_at(
        &self,
        path: &std::path::Path,
        nonce: &str,
    ) -> Option<DateTime<Utc>> {
        let source = self.source.as_ref()?;
        if self.expiry_foreground() != Foreground::Idle
            || self.background != Background::Clear
            || source.path != path
            || source.nonce != nonce
        {
            return None;
        }
        self.turn.as_ref().map(|turn| turn.at)
    }

    /// Watch holders must not wait on authority or a collector that is waiting on authority.
    pub fn try_current(&self) -> bool {
        self.try_current_with(|_| true)
    }

    pub fn idle_for_episode(
        &self,
        channel: u64,
        nonce: &str,
        path: &std::path::Path,
        file: (u64, u64),
    ) -> bool {
        self.foreground == Foreground::Idle
            && self.background == Background::Clear
            && self.source.as_ref().is_some_and(|source| {
                source.channel == channel
                    && source.nonce == nonce
                    && source.path == path
                    && source.file == file
            })
    }

    pub fn foreground_matches(
        &self,
        path: &std::path::Path,
        nonce: Option<&str>,
        file: Option<(u64, u64)>,
        channel: Option<u64>,
    ) -> bool {
        matches!(self.foreground, Foreground::Generating | Foreground::Tool)
            && self
                .source
                .as_ref()
                .zip(self.turn.as_ref())
                .is_some_and(|(source, turn)| {
                    source.path == path
                        && turn.at >= source.visit
                        && nonce.is_none_or(|nonce| nonce == source.nonce)
                        && file.is_none_or(|file| file == source.file)
                        && channel.is_none_or(|channel| channel == source.channel)
                })
    }

    pub fn same_turn(&self, other: &Self) -> bool {
        self.source == other.source && self.turn == other.turn
    }

    /// Revalidate the watcher read and observation under the same source authority.
    pub fn try_current_for_watcher(
        &self,
        matches_read: impl FnOnce(&TmuxSourceAuthority<'_>) -> bool,
    ) -> bool {
        self.try_current_with(|authority| {
            matches_read(authority)
                && (self.foreground == Foreground::Idle
                    || self.expires.is_some_and(|until| {
                        self.source
                            .as_ref()
                            .is_some_and(|source| clock(&source.session) < until)
                    }))
        })
    }

    fn try_current_with(
        &self,
        matches_read: impl FnOnce(&TmuxSourceAuthority<'_>) -> bool,
    ) -> bool {
        let Some(source) = &self.source else {
            return false;
        };
        session_host::try_with_tmux_source_authority(&source.session, |authority| {
            if self
                .expires
                .is_some_and(|until| clock(&source.session) >= until)
                || Source::current_under(authority).as_ref() != Some(source)
                || source.stamp() != self.stamp
                || !self.release_stop_current()
            {
                return false;
            }
            let state = match LEDGER.try_lock() {
                Ok(state) => state,
                Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return false,
            };
            state
                .entries
                .get(source)
                .is_some_and(|entry| entry.revision == self.revision && entry.turn == self.turn)
                && matches_read(authority)
        })
        .unwrap_or(false)
    }

    /// The current active turn must intersect the bytes the watcher actually opened.
    pub fn watcher_turn_floor(
        &self,
        channel: u64,
        path: &std::path::Path,
        file: SourceFileIdentity,
        range: &std::ops::Range<u64>,
    ) -> Option<u64> {
        if !matches!(self.foreground, Foreground::Generating | Foreground::Tool) {
            return None;
        }
        self.watcher_scoped_floor(channel, path, file, range)
    }

    pub fn watcher_turn_evidence(
        &self,
        channel: u64,
        path: &std::path::Path,
        file: SourceFileIdentity,
        range: &std::ops::Range<u64>,
    ) -> Foreground {
        if self
            .watcher_scoped_floor(channel, path, file, range)
            .is_none()
            || (self.foreground == Foreground::Idle
                && !(range.start < self.terminal && self.terminal <= range.end))
        {
            return Foreground::Unknown;
        }
        self.foreground
    }

    pub fn bind_released_turn(
        &mut self,
        channel: u64,
        path: &std::path::Path,
        file: SourceFileIdentity,
        range: &std::ops::Range<u64>,
    ) -> bool {
        if !self
            .watcher_scoped_floor(channel, path, file, range)
            .is_some_and(|floor| floor < range.start)
        {
            return false;
        }
        if matches!(self.foreground, Foreground::Unknown | Foreground::Submitted)
            && let Some(at) = self.final_stop(range)
        {
            self.foreground = Foreground::Idle;
            self.terminal = range.end;
            self.release_stop = Some((range.clone(), at));
        }
        true
    }

    fn final_stop(&self, range: &std::ops::Range<u64>) -> Option<DateTime<Utc>> {
        let source = self.source.as_ref()?;
        let turn = self.turn.as_ref()?;
        super::readiness::final_stop(
            &source.path,
            &source.nonce,
            range,
            turn.at.max(source.visit),
        )
    }

    fn release_stop_current(&self) -> bool {
        self.release_stop
            .as_ref()
            .is_none_or(|(range, at)| self.final_stop(range) == Some(*at))
    }

    fn watcher_scoped_floor(
        &self,
        channel: u64,
        path: &std::path::Path,
        file: SourceFileIdentity,
        range: &std::ops::Range<u64>,
    ) -> Option<u64> {
        let source = self.source.as_ref()?;
        let turn = self.turn.as_ref()?;
        #[cfg(unix)]
        let opened = match file {
            SourceFileIdentity::Unix { dev, ino } => Some((dev, ino)),
            SourceFileIdentity::Unavailable => None,
        };
        #[cfg(not(unix))]
        let opened = match file {
            SourceFileIdentity::Unavailable => None,
        };
        (opened == Some(source.file)
            && source.channel == channel
            && source.path == path
            && turn.at >= source.visit
            && range.start < range.end
            && turn.floor < range.end
            && range.end <= self.stamp.as_ref()?.len)
            .then_some(turn.floor)
    }
}
pub fn observe(session: &str) -> Snapshot {
    poll::start();
    observe_at(session, clock(session), false)
}

#[cfg(unix)]
pub fn recorded_idle(binding: RecordedBinding<'_>) -> bool {
    recorded(&binding).is_some_and(|snapshot| {
        snapshot.foreground == Foreground::Idle && snapshot.background == Background::Clear
    })
}

/// The pinned transcript's whole state, for an execution whose runtime binding is gone or stale.
#[cfg(unix)]
pub(crate) fn recorded(binding: &RecordedBinding<'_>) -> Option<Snapshot> {
    let source = Source::recorded(binding)?;
    let stamp = source.stamp()?;
    let mut previous = ledger()
        .entries
        .get(&source)
        .and_then(|entry| entry.frame.clone());
    let mut caught_up = None;
    for _ in 0..64 {
        let through = previous.as_ref().map_or(0, |frame| frame.through);
        let frame = transcript::read(&source, previous)?;
        if frame.stamp != stamp {
            return None;
        }
        if frame.caught_up() {
            caught_up = Some(frame);
            break;
        }
        if frame.through <= through {
            return None;
        }
        previous = Some(frame);
    }
    let mut frame = caught_up?;
    frame.children.refresh(&source);
    let (mut entry, mut pending) = {
        let state = ledger();
        (
            state.entries.get(&source).cloned().unwrap_or_default(),
            state
                .pending_prompts
                .get_key_value(&source.session)
                .map(|(session, prompt)| (session.clone(), prompt.clone()))
                .into_iter()
                .collect(),
        )
    };
    if !installable(&entry, &source, &frame) {
        return None;
    }
    fold(&mut entry, &mut pending, &source, &frame);
    let snapshot = make_snapshot(source.clone(), &entry, clock(&source.session), false);
    (Source::recorded(binding).as_ref() == Some(&source)
        && source.stamp().as_ref() == Some(&frame.stamp))
    .then_some(snapshot)
}

pub fn observe_for_stop(session: &str) -> Snapshot {
    poll::start();
    observe_at(session, clock(session), true)
}

fn clock(_session: &str) -> DateTime<Utc> {
    let now = Utc::now();
    #[cfg(any(test, feature = "test-support"))]
    if let Some(skew) = CLOCK_SKEW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(_session)
    {
        return now + *skew;
    }
    now
}

#[cfg(any(test, feature = "test-support"))]
static CLOCK_SKEW: LazyLock<Mutex<HashMap<String, chrono::Duration>>> =
    LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
pub fn advance_clock_for_tests(session: &str, by: chrono::Duration) {
    *CLOCK_SKEW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(session.to_owned())
        .or_insert_with(chrono::Duration::zero) += by;
}
fn observe_at(session: &str, now: DateTime<Utc>, explicit_stop: bool) -> Snapshot {
    let Some(source) = Source::current(session) else {
        return Snapshot::unknown();
    };
    let Some(frame) = read_source(&source) else {
        return Snapshot::unknown();
    };
    let mut state = ledger();
    if Source::current(session).as_ref() != Some(&source) {
        return Snapshot::unknown();
    }
    let Ledger {
        entries,
        pending_prompts,
    } = &mut *state;
    let Some(entry) = entry(entries, &source) else {
        return Snapshot::unknown();
    };
    if !installable(entry, &source, &frame) {
        return Snapshot::unknown();
    }
    let before = entry.clone();
    fold(entry, pending_prompts, &source, &frame);
    if *entry != before {
        entry.revision += 1;
    }
    let snapshot = make_snapshot(source, entry, now, explicit_stop);
    drop(state);
    if snapshot.current() {
        snapshot
    } else {
        Snapshot::unknown()
    }
}

fn make_snapshot(
    source: Source,
    entry: &Entry,
    now: DateTime<Utc>,
    explicit_stop: bool,
) -> Snapshot {
    let Some(frame) = &entry.frame else {
        return Snapshot::unknown();
    };
    let lease = entry.tools.lease_end(frame, now, entry.continuation);
    let open = explicit_stop && entry.tools.open_for_stop(frame, now, entry.continuation);
    let prompted = explicit_stop && entry.prompted.is_some() && entry.prompted == frame.turn;
    let foreground = foreground(entry, frame, now, lease.is_some() || open, prompted);
    let expires = match foreground {
        Foreground::Tool if !open => lease,
        Foreground::Generating if !prompted => frame
            .progress
            .map(|(_, at)| at + chrono::Duration::seconds(2)),
        Foreground::Submitted => frame.turn.as_ref().map(|turn| turn.at + tools::TOOL_LEASE),
        _ => None,
    };
    let stop_closed = foreground == Foreground::Unknown
        && !entry.tainted
        && !entry.tools.uncertain()
        && frame.caught_up()
        && frame.stopped > entry.continuation
        && frame
            .turn
            .as_ref()
            .is_some_and(|turn| frame.stopped > turn.floor);
    let coherent = !entry.tainted && frame.caught_up() && frame.turn.is_some();
    let background = if coherent {
        frame.children.state(&source)
    } else {
        Background::Unknown
    };
    let children = if coherent {
        frame.children.children()
    } else {
        Vec::new()
    };
    Snapshot {
        foreground,
        background,
        children,
        expires,
        source: Some(source),
        turn: frame.turn.clone(),
        revision: entry.revision,
        stamp: Some(frame.stamp.clone()),
        terminal: frame.terminal,
        stop_closed,
        release_stop: None,
    }
}
/// Footer reads use the timer's cached observation and never replay a rollout on its hot path.
pub fn cached_for_channel(channel: u64) -> Option<Snapshot> {
    let candidates: Vec<_> = ledger()
        .entries
        .keys()
        .filter(|source| source.channel == channel)
        .cloned()
        .collect();
    let mut current = candidates.into_iter().filter(|source| {
        source.stamp().is_some() && Source::current(&source.session).as_ref() == Some(source)
    });
    let source = current.next()?;
    if current.next().is_some() {
        return None;
    }
    let state = ledger();
    let snapshot = make_snapshot(
        source.clone(),
        state.entries.get(&source)?,
        clock(&source.session),
        false,
    );
    drop(state);
    snapshot.current().then_some(snapshot)
}

#[cfg(any(test, feature = "test-support"))]
pub fn poll_for_tests() {
    poll::tick();
}

#[cfg(any(test, feature = "test-support"))]
pub fn forget_for_tests(session: &str) {
    let mut state = ledger();
    state.entries.retain(|source, _| source.session != session);
    state.pending_prompts.remove(session);
}

#[cfg(any(test, feature = "test-support"))]
pub fn revision_for_tests(session: &str) -> Option<u64> {
    let source = Source::current(session)?;
    ledger().entries.get(&source).map(|entry| entry.revision)
}
