//! Why a hook's continuation adoption changed nothing, so the receiver can tell a pane it does
//! not manage from one whose binding is not ready yet.

use super::*;
use crate::services::session_host::{TmuxSourceAuthority, with_tmux_source_authority};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdoptSkip {
    PayloadNotUuid,
    UnmappedCommandSession,
    NotClaudeTui,
    MalformedBindingPath,
    /// The pane has no channel, so there is no log to write; a verified transcript is adopted in
    /// memory only.
    NoChannel,
    /// A file-less candidate on a pane the rehydrate pass maps, whose channel mapping lapsed.
    ChannelNotRestored,
    /// The command session names a pane whose runtime binding lapsed; the next pass registers it.
    RuntimeNotRestored,
    /// A return to a session the pane left that the hook could not prove; nothing is adopted.
    ResumeConflict,
    /// The hook names no transcript, so there is no candidate to check.
    PayloadPathMissing,
    /// The pane's binding event log could not be loaded; the hook is retried.
    HistoryUnreadable,
    SourceRejected(crate::services::claude_tui::source_verify::SourceRejection),
    /// The bound transcript was replaced or rewritten; the pane stays as it is.
    SourceAnomaly,
    /// The bound transcript's pinned file could not be read; the hook is retried.
    SourceUnreadable,
    /// A Herdr pane whose execution the latest reconcile did not admit; the hook is retried.
    HostNotAdmitted,
}

impl AdoptSkip {
    /// The pane a command session names and its binding. Only Claude TUI panes get a claude alias
    /// and explicit clears drop it with the binding, so a named pane without one only lapsed.
    /// A withheld Herdr pane is not handed out, so its source stays where it is.
    pub(super) fn bound_pane<'s>(
        state: &'s TuiPromptDedupeState,
        command_key: &PromptKey,
        skip: &mut Option<Self>,
    ) -> Option<(String, &'s TimedValue<TuiRuntimeBinding>)> {
        *skip = Some(Self::UnmappedCommandSession);
        let tmux_session_name = &state.tmux_by_provider_session.get(command_key)?.value;
        *skip = Some(Self::RuntimeNotRestored);
        let binding = state.runtime_by_tmux.get(tmux_session_name)?;
        *skip = Some(Self::HostNotAdmitted);
        if herdr_execution_withheld(tmux_session_name) {
            return None;
        }
        Some((tmux_session_name.clone(), binding))
    }

    /// Why a candidate logs nothing on a pane without a channel mapping; a file-less one on a pane
    /// the rehydrate pass maps is refused until that pass restores the mapping.
    pub(super) fn unlogged(no_channel: bool, tmux_session: &str, candidate: &str) -> Option<Self> {
        let mapped_by_pass = || super::super::pending::last_restore_outcome(tmux_session).is_some();
        let file_less = || !std::path::Path::new(candidate).is_file();
        match no_channel {
            true if file_less() && mapped_by_pass() => Some(Self::ChannelNotRestored),
            true => Some(Self::NoChannel),
            false => None,
        }
    }
}

type Explained = (Option<(String, String)>, Option<AdoptSkip>);

/// `adopt_claude_continuation_session` plus the reason when nothing was adopted or logged.
pub fn adopt_claude_continuation_explained(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
) -> Result<Explained, BindingPersistError> {
    adopt_claude_continuation_moved(command_session_id, payload_session_id, hook, false)
        .map(|(explained, _)| explained)
}

/// As `adopt_claude_continuation_explained`, with the session the pane was bound to when this
/// hook moved it on; `None` when the hook moved nothing, as a later hook of the same move does.
pub(crate) fn adopt_claude_continuation_moved(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
    refresh: bool,
) -> Result<(Explained, Option<String>), BindingPersistError> {
    let (mut failure, mut skip, mut previous) = (None, None, None);
    let adopted = adopt_continuation(
        command_session_id,
        payload_session_id,
        hook,
        refresh,
        &mut failure,
        &mut skip,
        &mut previous,
    );
    failure.map_or(Ok(((adopted, skip), previous)), Err)
}

/// Herdr panes by logical key: the latest installed or judged execution's nonce and whether a
/// reconcile admitted it. A withheld pane keeps its binding and cursor; tmux panes are not listed.
type HerdrExecutions = HashMap<String, (String, bool)>;

static HERDR_EXECUTIONS: LazyLock<Mutex<HerdrExecutions>> = LazyLock::new(Default::default);
// Until a Herdr pane is listed the hook path reads this flag and takes no lock; tests keep the flag
// per thread but run the same atomic operations on it.
#[cfg(not(any(test, feature = "test-support")))]
static LISTED: AtomicBool = AtomicBool::new(false);
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static LISTED: AtomicBool = const { AtomicBool::new(false) };
    #[cfg(test)]
    pub(crate) static HERDR_HOLD_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
use std::sync::atomic::{
    AtomicBool,
    Ordering::{AcqRel, Acquire},
};

fn listed<R>(read: impl FnOnce(&AtomicBool) -> R) -> R {
    #[cfg(not(any(test, feature = "test-support")))]
    return read(&LISTED);
    #[cfg(any(test, feature = "test-support"))]
    LISTED.with(read)
}

/// Per-pane locks ordering a listing against a handoff's owner judgement; outermost of the locks.
static LISTING_ORDER: LazyLock<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// The lock a handoff holds on `logical` from its owner judgement until its claim commits, so a
/// launch or reconcile lists the pane before that judgement or after the claim, never between.
pub fn herdr_listing_order(logical: &str) -> std::sync::Arc<Mutex<()>> {
    let mut locks = LISTING_ORDER.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(lock) = locks.get(logical).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = std::sync::Arc::new(Mutex::new(()));
    locks.insert(logical.to_owned(), std::sync::Arc::downgrade(&lock));
    lock
}

/// Changes `logical`'s hold in the source authority hooks adopt under, so a hook past its check
/// commits before the change returns and a later hook sees the change.
fn change_hold(logical: &str, change: impl FnOnce(&mut HerdrExecutions)) {
    let order = herdr_listing_order(logical);
    #[cfg(any(test, feature = "test-support"))]
    if let Err(std::sync::TryLockError::WouldBlock) = order.try_lock() {
        HOLD_CONTENDED.with_borrow(|sent| sent.as_ref().map(|tx| tx.send("listing contended")));
    }
    let _order = order.lock().unwrap_or_else(|p| p.into_inner());
    with_tmux_source_authority(logical, |_| {
        listed(|flag| flag.fetch_or(true, AcqRel));
        #[cfg(any(test, feature = "test-support"))]
        if let Err(std::sync::TryLockError::WouldBlock) = HERDR_EXECUTIONS.try_lock() {
            HOLD_CONTENDED.with_borrow(|sent| sent.as_ref().map(|tx| tx.send("hold contended")));
        }
        change(&mut HERDR_EXECUTIONS.lock().unwrap_or_else(|p| p.into_inner()));
    });
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Told when this thread's hold change waits on a handoff or a claim holding the map.
    pub static HOLD_CONTENDED: std::cell::RefCell<Option<std::sync::mpsc::Sender<&'static str>>> =
        const { std::cell::RefCell::new(None) };
    /// Parks this thread's next claim before it reads its admission, until the test resumes it.
    pub static ADMISSION_PAUSE: std::cell::RefCell<
        Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    > = const { std::cell::RefCell::new(None) };
    /// Admission reads this thread lets pass before `ADMISSION_PAUSE` parks one.
    pub static ADMISSION_PAUSE_SKIPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The admission a watcher claim on `logical` commits under, the map locked until it drops.
/// `Err` withholds a listed pane no reconcile admitted, or a Herdr host the map does not list.
#[allow(clippy::result_unit_err)]
pub fn herdr_claim_admission(
    logical: &str,
    herdr_host: bool,
) -> Result<Option<std::sync::MutexGuard<'static, HerdrExecutions>>, ()> {
    #[cfg(any(test, feature = "test-support"))]
    ADMISSION_PAUSE.with_borrow_mut(|pause| {
        pause.as_ref()?;
        let skips = ADMISSION_PAUSE_SKIPS.get();
        if skips > 0 {
            ADMISSION_PAUSE_SKIPS.set(skips - 1);
            return None;
        }
        let (paused, resume) = pause.take()?;
        paused.send(()).ok().and_then(|()| resume.recv().ok())
    });
    if !herdr_host && !listed(|flag| flag.load(Acquire)) {
        return Ok(None);
    }
    let executions = HERDR_EXECUTIONS.lock();
    let executions = executions.unwrap_or_else(|poison| poison.into_inner());
    match executions.get(logical) {
        Some((_, true)) => Ok(Some(executions)),
        None if !herdr_host => Ok(Some(executions)),
        _ => Err(()),
    }
}

/// A launch installed execution `nonce` on `logical`: it is held until a reconcile admits it, and
/// an earlier execution's admission ends here.
pub fn install_herdr_execution(logical: &str, nonce: &str) {
    change_hold(logical, |executions| {
        executions.insert(logical.to_owned(), (nonce.to_owned(), false));
    });
}

/// Restores a validated Pending execution without replacing a listed execution or its admission.
/// The caller holds listing order and source authority, after checking the row and spawn marker.
pub(crate) fn restore_herdr_execution_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    nonce: &str,
) -> bool {
    listed(|flag| flag.fetch_or(true, AcqRel));
    let mut executions = HERDR_EXECUTIONS.lock().unwrap_or_else(|p| p.into_inner());
    match executions.entry(authority.session().to_owned()) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert((nonce.to_owned(), false));
            true
        }
        std::collections::hash_map::Entry::Occupied(entry) => entry.get().0 == nonce,
    }
}

/// The reconcile admitted execution `nonce` on `logical`, unless a newer one is installed there.
pub fn admit_herdr_execution(logical: &str, nonce: &str) {
    change_hold(logical, |executions| {
        admit_current(executions, logical, nonce);
    });
}

pub fn admit_herdr_execution_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    nonce: &str,
) -> bool {
    listed(|flag| flag.fetch_or(true, AcqRel));
    let mut executions = HERDR_EXECUTIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    admit_current(&mut executions, authority.session(), nonce)
}

fn admit_current(executions: &mut HerdrExecutions, logical: &str, nonce: &str) -> bool {
    match executions.entry(logical.to_owned()) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert((nonce.to_owned(), true));
            true
        }
        std::collections::hash_map::Entry::Occupied(mut entry) if entry.get().0 == nonce => {
            entry.get_mut().1 = true;
            true
        }
        std::collections::hash_map::Entry::Occupied(_) => false,
    }
}

/// The reconcile refused execution `nonce` on `logical`, or could not name one (`None`): that
/// only withholds a listed pane, and a refusal of another execution leaves the listed one alone.
pub fn withhold_herdr_execution(logical: &str, nonce: Option<&str>) {
    change_hold(logical, |executions| {
        withhold_current(executions, logical, nonce)
    });
}

pub fn withhold_herdr_execution_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    nonce: &str,
) {
    listed(|flag| flag.fetch_or(true, AcqRel));
    let mut executions = HERDR_EXECUTIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    withhold_current(&mut executions, authority.session(), Some(nonce));
}

fn withhold_current(executions: &mut HerdrExecutions, logical: &str, nonce: Option<&str>) {
    match (executions.get_mut(logical), nonce) {
        (Some((listed, _)), Some(nonce)) if nonce != listed => {}
        (Some((_, admitted)), _) => *admitted = false,
        (None, Some(nonce)) => {
            drop(executions.insert(logical.to_owned(), (nonce.to_owned(), false)))
        }
        (None, None) => {}
    }
}

/// Execution `nonce` left `logical` for tmux: its listing ends, so the pane's hooks and watcher
/// read as tmux again. A newer execution listed there stays.
pub fn release_herdr_execution(logical: &str, nonce: &str) {
    change_hold(logical, |executions| {
        if executions
            .get(logical)
            .is_some_and(|(listed, _)| listed == nonce)
        {
            executions.remove(logical);
        }
    });
}

/// Whether a claim on `logical` may be withheld: a Herdr host, or a pane a launch listed.
/// Any other claim is admitted, whatever other panes are listed. Read under `herdr_listing_order`.
pub fn herdr_claim_may_be_withheld(logical: &str, herdr_host: bool) -> bool {
    herdr_host || herdr_execution_listed(logical)
}

/// Whether a launch or a reconcile listed `logical` as a Herdr pane, admitted or not.
pub fn herdr_execution_listed(logical: &str) -> bool {
    if !listed(|flag| flag.load(Acquire)) {
        return false;
    }
    let executions = HERDR_EXECUTIONS.lock();
    let executions = executions.unwrap_or_else(|poison| poison.into_inner());
    executions.contains_key(logical)
}

/// Whether this exact execution is still listed; read under the pane's source authority.
pub(crate) fn herdr_execution_is(logical: &str, nonce: &str) -> bool {
    let executions = HERDR_EXECUTIONS.lock();
    let executions = executions.unwrap_or_else(|poison| poison.into_inner());
    executions
        .get(logical)
        .is_some_and(|(listed, _)| listed == nonce)
}

/// The execution a launch or a reconcile last listed on `logical` as a Herdr pane. Read without
/// the listed flag, which a test keeps per thread; the lock is a leaf.
pub fn herdr_listed_execution(logical: &str) -> Option<String> {
    let executions = HERDR_EXECUTIONS.lock();
    let executions = executions.unwrap_or_else(|poison| poison.into_inner());
    executions.get(logical).map(|(nonce, _)| nonce.clone())
}

/// The execution listed on `logical` and whether a reconcile admitted it; the lock is a leaf.
pub fn herdr_listing(logical: &str) -> Option<(String, bool)> {
    let executions = HERDR_EXECUTIONS.lock();
    let executions = executions.unwrap_or_else(|poison| poison.into_inner());
    executions.get(logical).cloned()
}

pub fn admitted_herdr_source_at(channel: u64, logical: &str, nonce: &str) -> bool {
    use crate::services::tui_prompt_dedupe::binding_events::{
        BindingTarget, binding_events_since, codex::source_file_matches,
    };
    let order = herdr_listing_order(logical);
    let listed = order
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ready = with_tmux_source_authority(logical, |authority| {
        if crate::services::session_host::execution_closing(nonce)
            || !herdr_listing(logical).is_some_and(|(current, yes)| yes && current == nonce)
        {
            return false;
        }
        let Ok(events) = binding_events_since(channel, 0) else {
            return false;
        };
        let Some(event) = events.iter().rev().find(|event| {
            event.tmux_session == logical && !matches!(event.new, BindingTarget::Rejected { .. })
        }) else {
            return false;
        };
        if event.execution_nonce.as_deref() != Some(nonce) {
            return false;
        }
        let source = match &event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
            BindingTarget::Pending { .. } | BindingTarget::Rejected { .. } => return false,
        };
        source_file_matches(source)
            && runtime_binding_for_tmux_session_under_source_authority(authority).is_some_and(
                |live| {
                    let provider = match live.runtime_kind {
                        RuntimeHandoffKind::ClaudeTui => "claude",
                        RuntimeHandoffKind::CodexTui => "codex",
                        _ => return false,
                    };
                    event.provider == provider
                        && live.session_id.as_deref() == Some(source.session_id.as_str())
                        && std::path::Path::new(&live.output_path) == source.path
                },
            )
    });
    drop(listed);
    ready
}

/// Whether hooks must leave the pane on its current source; the lock is a leaf.
fn herdr_execution_withheld(logical: &str) -> bool {
    if !listed(|flag| flag.load(Acquire)) {
        return false;
    }
    #[cfg(test)]
    HERDR_HOLD_LOOKUPS.set(HERDR_HOLD_LOOKUPS.get() + 1);
    let executions = HERDR_EXECUTIONS.lock();
    let executions = executions.unwrap_or_else(|poison| poison.into_inner());
    executions
        .get(logical)
        .is_some_and(|(_, admitted)| !admitted)
}
