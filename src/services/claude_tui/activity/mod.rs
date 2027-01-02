mod background;
pub(crate) use background::Children;
pub mod events;
pub mod processes;
pub use background::{Background, Child, ChildCompletion, child_description};
mod hooks;
mod poll;
mod source;
mod tools;
mod transcript;

use crate::services::cluster::stream_relay::SourceFileIdentity;
use crate::services::session_host::{self, Osc7501State};
use chrono::{DateTime, Utc};
pub(super) use hooks::observe_hook;
pub(crate) use hooks::submitted;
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
use transcript::{Frame, Schedule, Turn};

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
    if frame.stamp.len < entry.high_water {
        entry.tainted = true;
    }
    entry.high_water = entry.high_water.max(frame.stamp.len);
    entry.turn = frame.turn.clone();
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
    read_chunks(source, 1)
}

fn read_caught_up(source: &Source) -> Option<Frame> {
    read_chunks(source, 64)
}

fn read_chunks(source: &Source, chunks: usize) -> Option<Frame> {
    let previous = ledger()
        .entries
        .get(source)
        .and_then(|entry| entry.frame.clone());
    let mut frame = transcript::read(source, previous)?;
    let stamp = frame.stamp.clone();
    for _ in 1..chunks {
        if frame.through == stamp.len {
            break;
        }
        let through = frame.through;
        frame = transcript::read(source, Some(frame))?;
        if frame.stamp != stamp || frame.through <= through {
            return None;
        }
    }
    frame.children.refresh(source);
    Some(frame)
}

fn installable(entry: &Entry, source: &Source, frame: &Frame) -> bool {
    source.stamp().as_ref() == Some(&frame.stamp)
        && entry
            .frame
            .as_ref()
            .is_none_or(|old| old.through <= frame.through && old.continued <= frame.continued)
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
    if frame.stamp.len <= entry.continuation {
        return Foreground::Unknown;
    }
    if frame.standalone_local {
        return Foreground::Idle;
    }
    let Some(turn) = &frame.turn else {
        return Foreground::Unknown;
    };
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
    if frame.uses.keys().all(|id| frame.results.contains(id))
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
    pub schedule: Schedule,
    source: Option<Source>,
    turn: Option<Turn>,
    revision: u64,
    stamp: Option<Stamp>,
    expires: Option<DateTime<Utc>>,
    terminal: u64,
    release_stop: Option<(std::ops::Range<u64>, DateTime<Utc>)>,
}
impl Snapshot {
    fn unknown() -> Self {
        Self {
            foreground: Foreground::Unknown,
            background: Background::Unknown("no_frame"),
            children: Vec::new(),
            schedule: Schedule::default(),
            source: None,
            turn: None,
            revision: 0,
            stamp: None,
            expires: None,
            terminal: 0,
            release_stop: None,
        }
    }
    fn valid_at(&self, source: &Source) -> bool {
        self.expires
            .is_none_or(|until| clock(&source.session) < until)
            && source.stamp() == self.stamp
            && self.release_stop_current()
    }

    fn matches_entry(&self, state: &Ledger, source: &Source) -> bool {
        state
            .entries
            .get(source)
            .is_some_and(|entry| entry.revision == self.revision && entry.turn == self.turn)
    }

    pub fn current(&self) -> bool {
        self.source.as_ref().is_some_and(|source| {
            Source::current(&source.session).as_ref() == Some(source)
                && self.valid_at(source)
                && self.matches_entry(&ledger(), source)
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
                        && turn.at >= source.stop_since
                        && nonce.is_none_or(|nonce| nonce == source.nonce)
                        && file.is_none_or(|file| file == source.file)
                        && channel.is_none_or(|channel| channel == source.channel)
                })
    }

    #[cfg(unix)]
    pub fn starts_at(&self, row: u64) -> bool {
        self.turn.as_ref().is_some_and(|turn| turn.floor == row)
    }

    pub fn same_turn(&self, other: &Self) -> bool {
        self.source == other.source && self.turn == other.turn
    }

    pub fn try_current(&self) -> bool {
        let Some(source) = &self.source else {
            return false;
        };
        session_host::try_with_tmux_source_authority(&source.session, |authority| {
            if Source::current_under(authority).as_ref() != Some(source) || !self.valid_at(source) {
                return false;
            }
            let state = match LEDGER.try_lock() {
                Ok(state) => state,
                Err(std::sync::TryLockError::Poisoned(poison)) => poison.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return false,
            };
            self.matches_entry(&state, source)
        })
        .unwrap_or(false)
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
    observe_at(session, clock(session))
}

#[cfg(unix)]
pub fn recorded_idle(binding: RecordedBinding<'_>) -> bool {
    recorded(&binding).is_some_and(|snapshot| {
        snapshot.foreground == Foreground::Idle && snapshot.background == Background::Clear
    })
}

#[cfg(unix)]
fn recorded(binding: &RecordedBinding<'_>) -> Option<Snapshot> {
    let source = Source::recorded(binding)?;
    let frame = read_caught_up(&source)?;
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
    let snapshot = make_snapshot(source.clone(), &entry, clock(&source.session), false, None);
    (Source::recorded(binding).as_ref() == Some(&source)
        && source.stamp().as_ref() == Some(&frame.stamp))
    .then_some(snapshot)
}

#[cfg(unix)]
pub fn pending_child(session: &str, channel: u64, nonce: &str) -> bool {
    poll::start();
    observe_with(session, clock(session), false, None, read_caught_up).is_some_and(|snapshot| {
        snapshot.background == Background::ChildPending
            && snapshot
                .source
                .is_some_and(|source| source.channel == channel && source.nonce == nonce)
    })
}

#[cfg(unix)]
pub(crate) fn work_for_idle_cleanup(session: &str) -> (Background, Schedule) {
    poll::start();
    observe_with(session, clock(session), false, None, read_caught_up).map_or_else(
        || (Background::Unknown("read_failed"), Schedule::default()),
        |snapshot| (snapshot.background, snapshot.schedule),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub static FINAL_HOOK_DURING_STOP: Mutex<Option<String>> = Mutex::new(None);

pub fn observe_for_stop(session: &str, reported: Option<Osc7501State>) -> Snapshot {
    poll::start();
    observe_with(session, clock(session), true, reported, read_caught_up)
        .unwrap_or_else(Snapshot::unknown)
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
fn observe_at(session: &str, now: DateTime<Utc>) -> Snapshot {
    observe_with(session, now, false, None, read_source).unwrap_or_else(Snapshot::unknown)
}

fn observe_with(
    session: &str,
    now: DateTime<Utc>,
    explicit_stop: bool,
    reported: Option<Osc7501State>,
    read: impl FnOnce(&Source) -> Option<Frame>,
) -> Option<Snapshot> {
    let source = Source::current(session)?;
    let frame = read(&source)?;
    let mut state = ledger();
    if Source::current(session).as_ref() != Some(&source) {
        return None;
    }
    let Ledger {
        entries,
        pending_prompts,
    } = &mut *state;
    let entry = entry(entries, &source)?;
    if !installable(entry, &source, &frame) {
        return None;
    }
    let before = entry.clone();
    fold(entry, pending_prompts, &source, &frame);
    if *entry != before {
        entry.revision += 1;
    }
    drop(state);
    #[cfg(any(test, feature = "test-support"))]
    if explicit_stop
        && FINAL_HOOK_DURING_STOP
            .lock()
            .unwrap()
            .take_if(|s| s == session)
            .is_some()
    {
        deliver_hook_for_tests(session, super::hook_server::HookEventKind::Stop, None);
    }
    let current = Source::current(session).filter(|s| s == &source)?;
    let state = ledger();
    let entry = state
        .entries
        .get(&source)
        .filter(|e| e.turn == frame.turn)?;
    let snapshot = make_snapshot(current, entry, now, explicit_stop, reported);
    (snapshot.stamp.as_ref() == Some(&frame.stamp) && snapshot.valid_at(&source))
        .then_some(snapshot)
}

fn make_snapshot(
    source: Source,
    entry: &Entry,
    now: DateTime<Utc>,
    explicit_stop: bool,
    reported: Option<Osc7501State>,
) -> Snapshot {
    let Some(frame) = &entry.frame else {
        return Snapshot::unknown();
    };
    let lease = entry.tools.lease_end(frame, now, entry.continuation);
    let unstopped = frame.stopped == 0
        && frame.turn.as_ref().is_some_and(|turn| {
            let stopped = entry.stopped_prompt.as_ref().map(|(id, _)| id);
            stopped.is_none_or(|id| turn.prompt.as_ref() != Some(id))
        });
    let asked = unstopped && reported == Some(Osc7501State::Blocked);
    let open = explicit_stop
        && entry
            .tools
            .open_for_stop(frame, now, entry.continuation, asked);
    let prompted = (unstopped && reported == Some(Osc7501State::Working))
        || (explicit_stop && entry.prompted.is_some() && entry.prompted == frame.turn);
    let active = lease.is_some() || open;
    let foreground = foreground(entry, frame, now, active, prompted);
    let expires = match foreground {
        Foreground::Tool if !open => lease,
        Foreground::Generating if !prompted => frame
            .progress
            .map(|(_, at)| at + chrono::Duration::seconds(2)),
        Foreground::Submitted => frame.turn.as_ref().map(|turn| turn.at + tools::TOOL_LEASE),
        _ => None,
    };
    let (background, children) = if entry.tainted {
        (Background::Unknown("tainted"), Vec::new())
    } else if !frame.caught_up() {
        (Background::Unknown("partial"), Vec::new())
    } else if frame.turn.is_none() {
        (Background::Unknown("no_turn"), Vec::new())
    } else {
        (frame.children.state(&source), frame.children.children())
    };
    Snapshot {
        foreground,
        background,
        children,
        schedule: frame.schedule.clone(),
        expires,
        source: Some(source),
        turn: frame.turn.clone(),
        revision: entry.revision,
        stamp: Some(frame.stamp.clone()),
        terminal: frame.terminal,
        release_stop: None,
    }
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
