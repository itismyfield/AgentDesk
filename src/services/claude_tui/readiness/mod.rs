//! Current-source Idle readiness; external Busy injection keeps its own entry path.
mod clear;
mod closed_turn;
#[cfg(unix)]
pub use source::adopt_awaiting_clear;
mod evidence;
mod restored_reply;
mod resume_record;
mod source;
#[cfg(unix)]
pub(crate) use source::launch_start_hook;
/// Ledger fixtures and the reservation hook upper-crate tests reuse (KRX-TS).
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(any(test, feature = "test-support"))]
#[path = "readiness_tests.rs"]
pub mod tests;
mod watched;
pub use watched::{Expiry, Unproven, WINDOW, WaitCause, watched};

use super::hook_server::HookEventKind;
use super::host_input::InputRun;
use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::binding_events::HookSignal;
use chrono::{DateTime, Utc};
use evidence::{End, Stamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use source::Source;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};

#[derive(Default)]
struct Entry {
    revision: u64,
    start: bool,
    clear_start: bool,
    /// Transcript length seen by the clear hook, or by a restored certificate over an empty tail.
    cleared: Option<u64>,
    /// Hook or restored certificate time when the clear transcript did not yet exist.
    clear_missing_at: Option<DateTime<Utc>>,
    #[cfg(unix)]
    launch_start: Option<HookSignal>,
    pending: Option<(u64, u64)>,
    compact: Option<u64>,
    submitted: bool,
    recovery: Option<(u64, DateTime<Utc>)>,
    file: Option<(u64, u64)>,
    high_water: u64,
    /// A resume start's transcript length and launch time; its history is no turn of this run.
    resumed: Option<(u64, DateTime<Utc>)>,
}
impl Entry {
    /// A restarted daemon's first look: everything up to the transcript's end is history.
    fn restart(tail: Option<&evidence::Tail>) -> Self {
        Self {
            recovery: Some((tail.map_or(0, |tail| tail.stamp.len), *STARTED)),
            ..Self::default()
        }
    }
    /// The accepted start no input of ours has consumed yet.
    fn start_open(&self) -> bool {
        self.start && !self.submitted && self.pending.is_none()
    }
    /// Only the restart's floor stands: nothing of ours is reserved, controlled or started.
    fn restart_floor(&self) -> bool {
        self.recovery.is_some_and(|(_, at)| at == *STARTED) && self.pending.is_none() && !self.start
    }
    /// The resumed start still admits its first input: only metadata followed it.
    fn resumed_quiet(&self, tail: &evidence::Tail) -> bool {
        self.start_open()
            && self
                .resumed
                .is_some_and(|(floor, launched)| tail.quiet_from(floor, launched))
    }
}
type FileKey = (PathBuf, (u64, u64), Option<String>);
struct FinalStop {
    stamp: Stamp,
    reply: Option<(u64, DateTime<Utc>)>,
}
#[derive(Default)]
struct Ledger {
    entries: HashMap<Source, Entry>,
    continuations: HashMap<FileKey, (u64, DateTime<Utc>)>,
    final_stops: HashMap<FileKey, FinalStop>,
    revision: u64,
    starts: HashMap<(String, String), (DateTime<Utc>, Source)>,
    unread_continuations: HashSet<(PathBuf, Option<String>)>,
    published: HashMap<FileKey, DateTime<Utc>>,
    dialogs: HashMap<String, Dialog>,
}
#[derive(Serialize, Deserialize)]
struct Dialog {
    nonce: String,
    at: DateTime<Utc>,
    open: bool,
}
impl Dialog {
    fn path(session: &str) -> Option<PathBuf> {
        let name = blake3::hash(session.as_bytes()).to_hex();
        resume_record::runtime_file("claude_dialogs", &name)
    }
    fn persist(&self, session: &str) -> std::io::Result<()> {
        let path = Self::path(session).ok_or(std::io::ErrorKind::NotFound)?;
        let text = serde_json::to_string(self)?;
        crate::domain::atomic_write::prepare(&path, &text)
            .and_then(|prepared| prepared.publish())
            .map(drop)
            .map_err(|failed| failed.error)
    }
    fn restore(session: &str, nonce: &str) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(Self::path(session)?).ok()?)
            .ok()
            .filter(|dialog: &Self| dialog.nonce == nonce)
    }
}
impl Ledger {
    fn dialog(&mut self, session: &str, nonce: &str) -> Option<&Dialog> {
        if !self.dialogs.contains_key(session)
            && let Some(dialog) = Dialog::restore(session, nonce)
        {
            self.dialogs.insert(session.into(), dialog);
        }
        self.dialogs
            .get(session)
            .filter(|dialog| dialog.nonce == nonce)
    }
}
pub(super) static STARTED: LazyLock<DateTime<Utc>> = LazyLock::new(Utc::now);
pub fn initialize() {
    LazyLock::force(&STARTED);
}
static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(|| Mutex::new(Ledger::default()));
static CHANGED: Condvar = Condvar::new();
fn ledger() -> MutexGuard<'static, Ledger> {
    LEDGER.lock().unwrap_or_else(|e| e.into_inner())
}
fn changed(state: &mut Ledger) {
    state.revision += 1;
    CHANGED.notify_all();
}

pub(super) fn final_stop(
    path: &Path,
    nonce: &str,
    range: &std::ops::Range<u64>,
    since: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let stamp = Stamp::read(path)?;
    let key = (path.to_path_buf(), stamp.file, Some(nonce.to_owned()));
    let state = LEDGER.try_lock().ok()?;
    let stop = state.final_stops.get(&key)?;
    let (reply_start, published) = stop.reply?;
    let legacy = (key.0.clone(), key.1, None);
    (stop.stamp == stamp
        && stamp.len == range.end
        && range.contains(&reply_start)
        && published >= since
        && state.published.get(&key) == Some(&published)
        && !state.continuations.contains_key(&legacy)
        && !state.unread_continuations.contains(&(key.0, key.2))
        && !state.unread_continuations.contains(&(legacy.0, None)))
    .then_some(published)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProofOrigin {
    Current,
    Resume,
    RestoredHard,
    RestoredReply,
}
pub struct Proof {
    source: Source,
    stamp: Option<Stamp>,
    revision: u64,
    clear: Option<clear::Evidence>,
    origin: ProofOrigin,
}
impl Proof {
    pub(crate) fn restart(&self) -> bool {
        use ProofOrigin::{RestoredHard, RestoredReply};
        matches!(self.origin, RestoredHard | RestoredReply)
    }
}
pub fn observe(session: &str, path: Option<&Path>) -> Option<Proof> {
    evidence(session, path, None, false)
}

/// A turn of the current source ended, including a hard terminal followed by session metadata.
#[cfg(unix)]
pub fn observe_terminal_completion(session: &str, path: &Path) -> bool {
    evidence(session, Some(path), None, true).is_some()
}
/// Herdr only: current evidence, else a pane that outlived the daemon restart idling on its
/// last hard terminal.
pub fn observe_restored(session: &str, path: Option<&Path>) -> Option<Proof> {
    evidence(session, path, Some(ProofOrigin::RestoredHard), false)
        .or_else(|| observe_restored_reply(session, path))
}
pub fn control_ready(session: &str, nonce: Option<&str>) -> bool {
    !dialog_open(session)
        && observe_restored(session, None).is_some_and(|proof| {
            nonce.is_none_or(|nonce| proof.source.nonce.as_deref() == Some(nonce))
        })
}
/// Only a pinned reply of this launch; never the composer's historical hard-terminal proof.
pub fn observe_restored_reply(session: &str, path: Option<&Path>) -> Option<Proof> {
    evidence(session, path, Some(ProofOrigin::RestoredReply), false)
        .filter(|proof| proof.origin == ProofOrigin::RestoredReply)
}
/// The shared observer stops at a `permission-mode`; a session-state block after a hard
/// terminal, with nothing else after it, is still that turn's end.
fn idle_reading(path: &Path, tail: &evidence::Tail) -> bool {
    use crate::services::tui_turn_state::TuiTurnState;
    match crate::services::claude_tui::transcript_tail::observe_transcript_turn_state(path) {
        TuiTurnState::Idle => true,
        TuiTurnState::Unknown => tail.end == End::Hard && tail.barrier > tail.terminal,
        _ => false,
    }
}
/// The incarnation was launched before this daemon run, so it never sent this run a Start.
fn launched_before_start(source: &Source) -> bool {
    source.nonce.as_deref().is_some_and(launched_before_run)
}
fn launched_before_run(nonce: &str) -> bool {
    crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", nonce)
        .is_ok_and(|ctx| ctx.created_at < *STARTED)
}
pub type FailedOpener = fn(&BindingContext, &str, &Path, (u64, u64)) -> Option<u64>;
static FAILED_OPENER: std::sync::OnceLock<FailedOpener> = std::sync::OnceLock::new();
pub fn install_failed_opener(read: FailedOpener) {
    let _ = FAILED_OPENER.set(read);
}
fn recorded_failure(source: &Source, tail: &evidence::Tail) -> Option<()> {
    let nonce = (source.nonce.as_deref()).filter(|_| tail.end == End::Failed)?;
    let context =
        crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", nonce);
    let opener = FAILED_OPENER.get()?(
        &context.ok()?,
        &source.native,
        &source.path,
        tail.stamp.file,
    )?;
    evidence::turn_failed(&source.path, opener, tail.terminal, &source.native)?.then_some(())
}
fn evidence(
    session: &str,
    path: Option<&Path>,
    origin: Option<ProofOrigin>,
    terminal_only: bool,
) -> Option<Proof> {
    let restart_ok = origin == Some(ProofOrigin::RestoredHard);
    let source = Source::current(session, path)?;
    let clear = clear::current(&source)?;
    if !terminal_only && compact_open(&source) {
        return None;
    }
    let mut tail = evidence::read(&source.path);
    if tail.as_ref().is_some_and(|tail| {
        tail.native
            .as_deref()
            .is_some_and(|native| native != source.native)
    }) {
        return None;
    }
    let failed = (tail.as_ref()).is_some_and(|tail| recorded_failure(&source, tail).is_some());
    let native_idle = failed
        || tail
            .as_ref()
            .is_none_or(|tail| idle_reading(&source.path, tail));
    let launched_before = restart_ok && launched_before_start(&source);
    let restorable = || {
        ledger()
            .entries
            .get(&source)
            .is_none_or(Entry::restart_floor)
    };
    let restored = tail
        .as_ref()
        .filter(|_| restorable())
        .and_then(|tail| resume_record::restored(&source, tail));
    let reply_current = origin == Some(ProofOrigin::RestoredReply)
        && native_idle
        && tail
            .as_ref()
            .is_some_and(|tail| restored_reply::current(&source, &tail.stamp));
    let mut state = ledger();
    // The restart forgot this execution's resume start; its record restores it, floor kept, ahead
    // of the early return an old cut or permission-marked history would otherwise take.
    if let Some(resumed) = restored
        && state.entries.get(&source).is_none_or(Entry::restart_floor)
    {
        let entry = state
            .entries
            .entry(source.clone())
            .or_insert_with(|| Entry::restart(tail.as_ref()));
        entry.start = true;
        entry.resumed = Some(resumed);
        entry.revision += 1;
    }
    if !native_idle
        && state
            .entries
            .get(&source)
            .is_none_or(|entry| !entry.start_open() || entry.resumed.is_none())
    {
        return None;
    }
    if state
        .unread_continuations
        .contains(&(source.path.clone(), source.nonce.clone()))
        || state
            .unread_continuations
            .contains(&(source.path.clone(), None))
    {
        return None;
    }
    let file = tail
        .as_ref()
        .map(|tail| (source.path.clone(), tail.stamp.file, source.nonce.clone()));
    let blocked = file.as_ref().and_then(|key| {
        state
            .continuations
            .get(key)
            .into_iter()
            .chain(state.continuations.get(&(key.0.clone(), key.1, None)))
            .max()
            .copied()
    });
    let final_stop = file
        .as_ref()
        .and_then(|key| state.final_stops.get(key))
        .map(|stop| stop.stamp.len);
    let entry = state
        .entries
        .entry(source.clone())
        .or_insert_with(|| Entry::restart(tail.as_ref()));
    if let Some(tail) = &tail {
        if entry.file.is_some_and(|file| file != tail.stamp.file)
            || tail.stamp.len < entry.high_water
        {
            entry.recovery = Some((tail.stamp.len, Utc::now()));
            entry.start = false;
            // A byte offset of the old file says nothing of the new one.
            entry.resumed = None;
            entry.revision += 1;
        }
        entry.file = Some(tail.stamp.file);
        entry.high_water = tail.stamp.len;
    }
    // The restart forgot this turn's Stop; the file still shows this execution's quiet Stop closed it.
    if native_idle
        && blocked.is_none()
        && entry.restart_floor()
        && let (Some(tail), Some(nonce)) = (&tail, source.nonce.as_deref())
        && let Ok(ctx) =
            crate::services::tui_prompt_dedupe::binding_context::execution_context("claude", nonce)
        && (failed
            || closed_turn::closed_since(&source.path, &tail.stamp, &source.native, ctx.created_at))
    {
        entry.recovery = None;
    }
    let clear_at = entry.clear_missing_at.filter(|_| entry.cleared.is_none());
    let clear_floor = entry.cleared.or(clear_at.map(|_| 0));
    if let Some(tail) = &mut tail {
        let floor = entry
            .pending
            .map(|(floor, _)| floor)
            .into_iter()
            .chain(entry.recovery.map(|(floor, _)| floor))
            .chain(blocked.map(|(floor, _)| floor))
            .chain(entry.resumed.map(|(floor, _)| floor))
            .chain(clear_floor)
            .max();
        if let Some(floor) = floor
            && tail.activity <= floor
            && tail.terminal > floor
            && let Some(activity) = evidence::activity_after(
                &source.path,
                floor,
                tail.terminal,
                &source.native,
                blocked.map(|(_, at)| at).max(clear_at),
            )
        {
            (tail.activity_start, tail.activity, tail.activity_at) = activity;
        }
        if Stamp::read(&source.path).as_ref() != Some(&tail.stamp) {
            return None;
        }
    }
    // A stop that ended its turn unanswered leaves no terminal; it settles only that turn's fence.
    let stopped = native_idle
        && blocked.is_none()
        && crate::services::claude::herdr_unanswered_stop::settled_end(&source.path)
            .is_some_and(|end| entry.pending.is_none_or(|(floor, _)| floor < end));
    let settled = stopped
        || (native_idle
            && match &tail {
                Some(tail) => {
                    let ends_after = |floor| {
                        tail.activity_start >= floor
                            && tail.activity > floor
                            && tail.terminal >= tail.activity
                    };
                    let recovered = entry.recovery.is_none_or(|(floor, _)| ends_after(floor));
                    let after_pending = entry.pending.is_none_or(|(floor, _)| ends_after(floor));
                    let after_clear = !entry.clear_start
                        || (clear_floor.is_some_and(ends_after)
                            && clear_at.is_none_or(|at| tail.activity_at.is_some_and(|seen| seen > at)));
                    // Finishing an old partial row is not activity from the requested continuation.
                    let after_continuation = blocked.is_none_or(|(floor, at)| {
                        ends_after(floor) && tail.activity_at.is_some_and(|seen| seen > at)
                    });
                    let terminal = failed
                        || matches!(tail.end, End::Hard | End::Reply)
                        || (tail.end == End::Summary
                            && final_stop.is_some_and(|floor| tail.activity <= floor));
                    (terminal && after_clear && recovered && after_pending && after_continuation)
                        || (!terminal_only && entry.start_open() && tail.empty && blocked.is_none())
                }
                None => {
                    !terminal_only
                        && entry.start_open()
                        && entry.file.is_none()
                        && matches!(source.path.try_exists(), Ok(false))
                }
            })
            // A resumed run's terminal is its own; the old history's never settles it.
            && entry.resumed.is_none_or(|(floor, _)| {
                tail.as_ref().is_none_or(|tail| tail.activity > floor)
            });
    if terminal_only && !settled {
        return None;
    }
    // A resumed session idles at its composer whatever its old history ends with.
    let resumed = !settled
        && blocked.is_none()
        && tail.as_ref().is_some_and(|tail| entry.resumed_quiet(tail));
    // Only the restart's own floor, over a hard terminal nothing followed.
    let restart = restart_ok
        && !settled
        && !resumed
        && native_idle
        && !entry.start
        && entry.pending.is_none()
        && blocked.is_none()
        && tail.as_ref().is_some_and(|tail| {
            entry.recovery.is_some_and(|(floor, at)| {
                at == *STARTED
                    && tail.end == End::Hard
                    && tail.activity <= tail.terminal
                    && tail.terminal <= floor
                    && tail.barrier <= floor
            })
        })
        && launched_before;
    let reply = reply_current && !settled && !resumed && entry.restart_floor() && blocked.is_none();
    if !settled && !resumed && !restart && !reply {
        return None;
    }
    if entry.pending.take().is_some() {
        entry.revision += 1;
    }
    let proof = Proof {
        source,
        stamp: tail.map(|t| t.stamp),
        revision: entry.revision,
        clear,
        origin: if settled {
            ProofOrigin::Current
        } else if resumed {
            ProofOrigin::Resume
        } else if restart {
            ProofOrigin::RestoredHard
        } else {
            ProofOrigin::RestoredReply
        },
    };
    drop(state);
    (Source::current(session, path).as_ref() == Some(&proof.source)
        && clear::current(&proof.source) == Some(proof.clear.clone()))
    .then_some(proof)
}
pub fn compacting(session: &str, send: impl FnOnce() -> InputRun) -> InputRun {
    let source = Source::current(session, None);
    let floor = source
        .as_ref()
        .and_then(|source| Stamp::read(&source.path))
        .map_or(0, |stamp| stamp.len);
    let run = send();
    if run == InputRun::Applied
        && let Some(source) = source
    {
        let mut state = ledger();
        let entry = state.entries.entry(source).or_default();
        entry.compact = Some(floor);
        entry.revision += 1;
        changed(&mut state);
    }
    run
}

fn compact_open(source: &Source) -> bool {
    let compact = || ledger().entries.get(source)?.compact;
    let Some(floor) = compact() else {
        return false;
    };
    let ended = evidence::read(&source.path).is_some_and(|tail| {
        tail.stamp.len < floor
            || tail.from > floor
            || tail.activity.min(tail.terminal) > floor
            || tail.control_end > floor
    });
    if ended && let Some(entry) = ledger().entries.get_mut(source) {
        entry.compact = entry.compact.filter(|&newer| newer > floor);
    }
    !ended
}

pub fn reserve(proof: Proof) -> Option<Reservation> {
    let current = evidence(
        &proof.source.session,
        Some(&proof.source.path),
        Some(proof.origin),
        false,
    )?;
    if current.source != proof.source
        || current.origin != proof.origin
        || current.stamp != proof.stamp
        || current.revision != proof.revision
        || current.clear != proof.clear
    {
        return None;
    }
    reserve_source(
        proof.source,
        proof.stamp,
        proof.clear,
        Some((proof.origin, proof.revision)),
    )
}

#[cfg(unix)]
fn followup_source(session: &str, path: Option<&Path>) -> Option<Source> {
    use super::source_verify::{FirstRecord, OpenedTranscript, observe_transcript};
    let source = Source::current(session, path)?;
    if let OpenedTranscript::Opened {
        first: FirstRecord::Session(native),
        ..
    } = observe_transcript(&source.path).ok()?
        && native != source.native
    {
        return None;
    }
    (!compact_open(&source)).then_some(source)
}

#[cfg(unix)]
pub(crate) fn reserve_followup(session: &str, path: Option<&Path>) -> Option<Reservation> {
    let source = followup_source(session, path)?;
    let clear = clear::current(&source)?;
    let stamp = Stamp::read(&source.path);
    reserve_source(source, stamp, clear, None)
}

#[cfg(unix)]
pub(crate) fn followup_target(session: &str, path: Option<&Path>) -> bool {
    followup_source(session, path).is_some_and(|source| clear::current(&source).is_some())
}

fn reserve_source(
    source: Source,
    stamp: Option<Stamp>,
    clear: Option<clear::Evidence>,
    proof: Option<(ProofOrigin, u64)>,
) -> Option<Reservation> {
    if dialog_open(&source.session) || !clear::claim(&source, clear.as_ref()) {
        return None;
    }
    let mut state = ledger();
    if let Some((_, revision)) = proof
        && state
            .entries
            .get(&source)
            .is_none_or(|entry| entry.revision != revision || entry.pending.is_some())
    {
        drop(state);
        clear::release(&source, clear.as_ref());
        return None;
    }
    let entry = state.entries.entry(source.clone()).or_default();
    if entry.clear_start && stamp.as_ref().is_none_or(|s| s.len == 0) && entry.cleared.is_none() {
        entry.cleared = Some(0);
    }
    entry.revision += 1;
    entry
        .pending
        .get_or_insert((stamp.as_ref().map_or(0, |s| s.len), entry.revision));
    let revision = entry.revision;
    changed(&mut state);
    Some(Reservation {
        source,
        origin: proof.map(|(origin, _)| origin),
        stamp,
        revision,
        clear,
    })
}
pub struct Reservation {
    source: Source,
    origin: Option<ProofOrigin>,
    stamp: Option<Stamp>,
    revision: u64,
    clear: Option<clear::Evidence>,
}
impl Reservation {
    #[cfg(unix)]
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }
    pub(crate) fn current(&self) -> bool {
        if Source::current(&self.source.session, Some(&self.source.path)).as_ref()
            != Some(&self.source)
            || clear::current(&self.source) != Some(self.clear.clone())
        {
            return false;
        }
        let stamp = Stamp::read(&self.source.path);
        let Some(origin) = self.origin else {
            return self.stamp.as_ref().is_none_or(|before| {
                stamp.is_some_and(|now| now.file == before.file && now.len >= before.len)
            });
        };
        stamp == self.stamp
            && (origin != ProofOrigin::RestoredReply
                || self
                    .stamp
                    .as_ref()
                    .is_some_and(|stamp| restored_reply::current(&self.source, stamp)))
            && ledger()
                .entries
                .get(&self.source)
                .is_some_and(|entry| entry.revision == self.revision)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn not_sent_for_test(self) {
        self.not_sent()
    }

    /// Only a known pre-key refusal releases a local reservation; uncertainty stays fenced.
    pub(crate) fn not_sent(self) {
        let mut released = false;
        let mut state = ledger();
        if let Some(entry) = state.entries.get_mut(&self.source)
            && entry
                .pending
                .is_some_and(|(_, token)| token == self.revision)
        {
            entry.pending = None;
            entry.revision += 1;
            released = true;
            changed(&mut state);
        }
        drop(state);
        if released {
            clear::release(&self.source, self.clear.as_ref());
        }
    }
    pub(crate) fn sent(self) {
        let mut state = ledger();
        if let Some(entry) = state.entries.get_mut(&self.source) {
            entry.submitted = true;
        }
    }
}

pub(super) fn note_session_state(
    context: Option<&BindingContext>,
    published: Option<DateTime<Utc>>,
    payload: &Value,
) {
    let (Some(ctx), Some(at)) = (context, published) else {
        return;
    };
    if ctx.provider != "claude"
        || source::nonce(&ctx.tmux_session) != Some(Some(ctx.execution_nonce.clone()))
    {
        return;
    }
    let mut state = ledger();
    if state
        .dialog(&ctx.tmux_session, &ctx.execution_nonce)
        .is_some_and(|seen| seen.at >= at)
    {
        return;
    }
    let dialog = Dialog {
        nonce: ctx.execution_nonce.clone(),
        at,
        open: payload["waiting_for"] == "dialog open",
    };
    if let Err(error) = dialog.persist(&ctx.tmux_session) {
        tracing::warn!(session = %ctx.tmux_session, open = dialog.open, %error,
            "Claude dialog state not kept on disk");
    }
    state.dialogs.insert(ctx.tmux_session.clone(), dialog);
    changed(&mut state);
}

pub(crate) fn dialog_open(session: &str) -> bool {
    source::nonce(session).flatten().is_some_and(|nonce| {
        ledger()
            .dialog(session, &nonce)
            .is_some_and(|dialog| dialog.open)
    })
}

/// Both root output blocking and feedback continuation use this same fence before replying.
pub fn note_hook(
    provider: &str,
    kind: &HookEventKind,
    routed: &str,
    payload: &Value,
    context: Option<&BindingContext>,
    published: Option<DateTime<Utc>>,
    continuing: bool,
) {
    if provider != "claude"
        || !matches!(
            kind,
            HookEventKind::Stop | HookEventKind::SessionStart | HookEventKind::UserPromptSubmit
        )
    {
        return;
    }
    let Some(path) = payload["transcript_path"].as_str().map(PathBuf::from) else {
        return;
    };
    let native = payload["session_id"].as_str().unwrap_or(routed);
    let supplied_context = context.is_some();
    let context = context.filter(|ctx| {
        ctx.provider == "claude"
            && if *kind == HookEventKind::SessionStart || continuing {
                crate::services::tui_prompt_dedupe::binding_context::execution_context(
                    "claude",
                    &ctx.execution_nonce,
                )
                .is_ok_and(|canonical| canonical == **ctx)
            } else {
                source::nonce(&ctx.tmux_session) == Some(Some(ctx.execution_nonce.clone()))
            }
    });
    if supplied_context && context.is_none() {
        return;
    }
    if *kind != HookEventKind::SessionStart {
        if let Some(ctx) = context
            && let Some(current) = Source::current(&ctx.tmux_session, None)
            && (current.native != native || current.path != path)
        {
            return;
        }
        if let Some(tail) = evidence::read(&path) {
            if published.is_some_and(|at| tail.activity_at.is_some_and(|seen| seen > at)) {
                return;
            }
        }
    }
    #[cfg(unix)]
    if *kind == HookEventKind::SessionStart && payload["source"] == "clear" {
        source::note_clear(context, published, native, &path);
    }
    let mut state = ledger();
    if *kind == HookEventKind::SessionStart {
        if let (Some(ctx), Some(at)) = (context, published)
            && at >= *STARTED
            && at >= ctx.created_at
            && matches!(
                payload["source"].as_str(),
                Some("startup" | "resume" | "clear")
            )
            && (matches!(payload["source"].as_str(), Some("clear" | "resume"))
                || ctx
                    .expected_native_session_id
                    .as_deref()
                    .is_none_or(|expected| expected == native))
            && ctx.provider_root.as_deref().is_some_and(|root| {
                super::source_verify::is_top_level_transcript(root, &path, native)
            })
        {
            let start_key = (ctx.tmux_session.clone(), ctx.execution_nonce.clone());
            if state
                .starts
                .get(&start_key)
                .is_some_and(|(seen, _)| *seen >= at)
            {
                return;
            }
            let source = Source {
                session: ctx.tmux_session.clone(),
                nonce: Some(ctx.execution_nonce.clone()),
                native: native.into(),
                path,
            };
            state.starts.insert(start_key, (at, source.clone()));
            state.entries.retain(|old, _| {
                old.session != source.session || old.nonce != source.nonce || old == &source
            });
            let metadata = source.path.metadata();
            let stamp = metadata.as_ref().ok().and_then(Stamp::of);
            let resumed = (payload["source"] == "resume")
                .then(|| (stamp.as_ref().map_or(0, |stamp| stamp.len), ctx.created_at));
            // Recorded before the hook answers, and only for the execution its spawn marker names.
            if resumed.is_some()
                && let Some(stamp) = &stamp
                && source::nonce(&ctx.tmux_session) == Some(Some(ctx.execution_nonce.clone()))
            {
                resume_record::write(
                    &resume_record::Record::accepted(ctx, &source, stamp, at),
                    crate::domain::file_sync::fsync_parent_dir,
                );
            }
            let entry = state.entries.entry(source).or_default();
            entry.start = true;
            entry.resumed = resumed;
            entry.clear_start = payload["source"] == "clear";
            entry.cleared = stamp.filter(|_| entry.clear_start).map(|stamp| stamp.len);
            entry.clear_missing_at = (entry.clear_start
                && metadata.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
            .then_some(at);
            #[cfg(unix)]
            {
                entry.launch_start = (payload["source"] == "startup" && ctx.launch_mode == "fresh")
                    .then(|| HookSignal {
                        published_at: Some(at),
                        ..HookSignal::from_payload("session_start", payload)
                    });
            }
            entry.recovery = None;
            entry.revision += 1;
            changed(&mut state);
        }
        return;
    }
    if let Some(ctx) = context {
        state
            .entries
            .entry(Source {
                session: ctx.tmux_session.clone(),
                nonce: Some(ctx.execution_nonce.clone()),
                native: native.into(),
                path: path.clone(),
            })
            .or_insert_with(|| Entry {
                recovery: Some((Stamp::read(&path).map_or(0, |stamp| stamp.len), *STARTED)),
                ..Entry::default()
            });
    }
    let nonce = context.map(|ctx| ctx.execution_nonce.clone()).or_else(|| {
        let mut sources = state.entries.keys().filter(|source| {
            source.path == path && source::nonce(&source.session) == Some(source.nonce.clone())
        });
        let first = sources.next()?.nonce.clone();
        sources.next().is_none().then_some(first).flatten()
    });
    let Some(stamp) = Stamp::read(&path) else {
        if continuing {
            state.unread_continuations.insert((path.clone(), nonce));
            for (source, entry) in &mut state.entries {
                if source.path == path
                    && context.is_none_or(|ctx| {
                        source.nonce.as_deref() == Some(ctx.execution_nonce.as_str())
                    })
                {
                    entry.revision += 1;
                }
            }
            changed(&mut state);
        }
        return;
    };
    let key = (path.clone(), stamp.file, nonce.clone());
    if let Some(at) = published {
        if state.published.get(&key).is_some_and(|seen| *seen >= at) {
            return;
        }
        state.published.insert(key.clone(), at);
    }
    if *kind == HookEventKind::UserPromptSubmit && context.is_some() {
        for (source, entry) in &mut state.entries {
            if source.path == path
                && context
                    .is_none_or(|ctx| source.nonce.as_deref() == Some(ctx.execution_nonce.as_str()))
            {
                entry.pending = Some((stamp.len, entry.revision + 1));
            }
        }
    }
    if continuing {
        for (source, entry) in &mut state.entries {
            if source.path == path
                && context
                    .is_none_or(|ctx| source.nonce.as_deref() == Some(ctx.execution_nonce.as_str()))
            {
                entry.start = false;
            }
        }
        state
            .continuations
            .insert(key.clone(), (stamp.len, published.unwrap_or_else(Utc::now)));
        state.final_stops.remove(&key);
    } else if let Some(tail) = evidence::read(&path)
        && *kind == HookEventKind::Stop
        && !super::memento_feedback::stop_hook_active(payload)
        && context.is_some()
        && published.is_some_and(|at| tail.activity_at.is_some_and(|seen| seen <= at))
        && payload["last_assistant_message"]
            .as_str()
            .is_some_and(|text| tail.assistant.as_deref() == Some(text))
    {
        if state.continuations.get(&key).is_none_or(|(floor, at)| {
            tail.activity_start >= *floor
                && tail.activity > *floor
                && tail.activity_at.is_some_and(|seen| seen > *at)
        }) {
            state.unread_continuations.remove(&(path.clone(), nonce));
            state.continuations.remove(&key);
            let reply = published
                .filter(|at| {
                    tail.end == End::Reply
                        && tail.terminal == tail.activity
                        && tail.native.as_deref() == Some(native)
                        && *at <= Utc::now()
                        && context.is_some_and(|ctx| {
                            crate::services::tui_prompt_dedupe::binding_context::execution_context(
                                "claude",
                                &ctx.execution_nonce,
                            )
                            .is_ok_and(|canonical| canonical == *ctx)
                        })
                })
                .map(|at| (tail.activity_start, at));
            state.final_stops.insert(
                key,
                FinalStop {
                    stamp: tail.stamp,
                    reply,
                },
            );
            for (source, entry) in &mut state.entries {
                if source.path == path
                    && entry
                        .recovery
                        .is_some_and(|(_, restored)| published.is_some_and(|at| at >= restored))
                {
                    entry.recovery = None;
                }
            }
        }
    }
    // Invalidate every outstanding proof of this exact file before returning a continuation.
    for (source, entry) in &mut state.entries {
        if source.path == path
            && context
                .is_none_or(|ctx| source.nonce.as_deref() == Some(ctx.execution_nonce.as_str()))
        {
            entry.revision += 1;
        }
    }
    changed(&mut state);
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use source::CLEAR_AFTER_PUBLICATION;

#[cfg(unix)]
pub(crate) use source::clear_wakeable;
