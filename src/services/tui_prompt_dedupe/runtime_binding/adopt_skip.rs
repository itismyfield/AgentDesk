use std::sync::MutexGuard;
use std::sync::atomic::{
    AtomicBool,
    Ordering::{AcqRel, Acquire},
};

use super::*;
use crate::services::session_host::{TmuxSourceAuthority, with_tmux_source_authority};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdoptSkip {
    PayloadNotUuid,
    UnmappedCommandSession,
    NotClaudeTui,
    MalformedBindingPath,
    NoChannel,
    ChannelNotRestored,
    RuntimeNotRestored,
    ResumeConflict,
    PayloadPathMissing,
    HistoryUnreadable,
    SourceRejected(crate::services::claude_tui::source_verify::SourceRejection),
    SourceAnomaly,
    SourceUnreadable,
    HostNotAdmitted,
}

impl AdoptSkip {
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
        if hosted_execution_withheld(tmux_session_name) {
            return None;
        }
        Some((tmux_session_name.clone(), binding))
    }
}

type Explained = (Option<(String, String)>, Option<AdoptSkip>);

#[cfg(any(test, feature = "test-support"))]
pub fn adopt_claude_continuation_explained(
    command_session_id: &str,
    payload_session_id: &str,
    hook: &HookSignal,
) -> Result<Explained, BindingPersistError> {
    adopt_claude_continuation_moved(command_session_id, payload_session_id, hook, false)
        .map(|(explained, _)| explained)
}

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

type HostedExecutions = HashMap<String, (String, bool)>;

struct HostedRegistry {
    ever_listed: AtomicBool,
    executions: LazyLock<Mutex<HostedExecutions>>,
}

impl HostedRegistry {
    const fn new() -> Self {
        Self {
            ever_listed: AtomicBool::new(false),
            executions: LazyLock::new(Default::default),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HostedExecutions> {
        self.executions.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lock_for_change(&self) -> MutexGuard<'_, HostedExecutions> {
        self.ever_listed.fetch_or(true, AcqRel);
        #[cfg(any(test, feature = "test-support"))]
        if let Err(std::sync::TryLockError::WouldBlock) = self.executions.try_lock() {
            HOLD_CONTENDED.with_borrow(|sent| sent.as_ref().map(|tx| tx.send("hold contended")));
        }
        self.lock()
    }

    fn ever_listed(&self) -> bool {
        self.ever_listed.load(Acquire)
    }

    fn withheld(&self, logical: &str) -> bool {
        if !self.ever_listed() {
            return false;
        }
        #[cfg(test)]
        HOSTED_HOLD_LOOKUPS.set(HOSTED_HOLD_LOOKUPS.get() + 1);
        self.lock()
            .get(logical)
            .is_some_and(|(_, admitted)| !admitted)
    }
}

static HOSTED_EXECUTIONS: HostedRegistry = HostedRegistry::new();

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static HOOK_REGISTRY: HostedRegistry;
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn with_empty_hosted_hook_registry<R>(hook: impl FnOnce() -> R) -> R {
    HOOK_REGISTRY.sync_scope(HostedRegistry::new(), hook)
}

static LISTING_ORDER: LazyLock<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>> =
    LazyLock::new(Default::default);

pub fn hosted_listing_order(logical: &str) -> std::sync::Arc<Mutex<()>> {
    let mut locks = LISTING_ORDER.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(lock) = locks.get(logical).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = std::sync::Arc::new(Mutex::new(()));
    locks.insert(logical.to_owned(), std::sync::Arc::downgrade(&lock));
    lock
}

fn change_hold(logical: &str, change: impl FnOnce(&mut HostedExecutions)) {
    let order = hosted_listing_order(logical);
    #[cfg(any(test, feature = "test-support"))]
    if let Err(std::sync::TryLockError::WouldBlock) = order.try_lock() {
        HOLD_CONTENDED.with_borrow(|sent| sent.as_ref().map(|tx| tx.send("listing contended")));
    }
    let _order = order.lock().unwrap_or_else(|p| p.into_inner());
    with_tmux_source_authority(logical, |_| {
        change(&mut HOSTED_EXECUTIONS.lock_for_change());
    });
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    #[cfg(test)]
    pub(crate) static HOSTED_HOLD_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub static HOLD_CONTENDED: std::cell::RefCell<Option<std::sync::mpsc::Sender<&'static str>>> =
        const { std::cell::RefCell::new(None) };
    pub static ADMISSION_PAUSE: std::cell::RefCell<
        Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    > = const { std::cell::RefCell::new(None) };
    pub static ADMISSION_PAUSE_SKIPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[allow(clippy::result_unit_err)]
pub fn hosted_claim_admission(
    logical: &str,
    hosted_host: bool,
) -> Result<Option<MutexGuard<'static, HostedExecutions>>, ()> {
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
    if !hosted_host && !HOSTED_EXECUTIONS.ever_listed() {
        return Ok(None);
    }
    let executions = HOSTED_EXECUTIONS.lock();
    match executions.get(logical) {
        Some((_, true)) => Ok(Some(executions)),
        None if !hosted_host => Ok(Some(executions)),
        _ => Err(()),
    }
}

pub fn install_hosted_execution(logical: &str, nonce: &str) {
    change_hold(logical, |executions| {
        executions.insert(logical.to_owned(), (nonce.to_owned(), false));
    });
}

pub(crate) fn restore_hosted_execution_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    nonce: &str,
) -> bool {
    let mut executions = HOSTED_EXECUTIONS.lock_for_change();
    match executions.entry(authority.session().to_owned()) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert((nonce.to_owned(), false));
            true
        }
        std::collections::hash_map::Entry::Occupied(entry) => entry.get().0 == nonce,
    }
}

pub fn admit_hosted_execution(logical: &str, nonce: &str) {
    change_hold(logical, |executions| {
        admit_current(executions, logical, nonce);
    });
}

pub fn admit_hosted_execution_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    nonce: &str,
) -> bool {
    let mut executions = HOSTED_EXECUTIONS.lock_for_change();
    admit_current(&mut executions, authority.session(), nonce)
}

fn admit_current(executions: &mut HostedExecutions, logical: &str, nonce: &str) -> bool {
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

pub fn withhold_hosted_execution(logical: &str, nonce: Option<&str>) {
    change_hold(logical, |executions| {
        withhold_current(executions, logical, nonce)
    });
}

pub fn withhold_hosted_execution_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    nonce: &str,
) {
    let mut executions = HOSTED_EXECUTIONS.lock_for_change();
    withhold_current(&mut executions, authority.session(), Some(nonce));
}

fn withhold_current(executions: &mut HostedExecutions, logical: &str, nonce: Option<&str>) {
    match (executions.get_mut(logical), nonce) {
        (Some((listed, _)), Some(nonce)) if nonce != listed => {}
        (Some((_, admitted)), _) => *admitted = false,
        (None, Some(nonce)) => {
            drop(executions.insert(logical.to_owned(), (nonce.to_owned(), false)))
        }
        (None, None) => {}
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn release_hosted_execution(logical: &str, nonce: &str) {
    change_hold(logical, |executions| {
        if executions
            .get(logical)
            .is_some_and(|(listed, _)| listed == nonce)
        {
            executions.remove(logical);
        }
    });
}

pub fn hosted_execution_listed(logical: &str) -> bool {
    HOSTED_EXECUTIONS.ever_listed() && HOSTED_EXECUTIONS.lock().contains_key(logical)
}

pub(crate) fn hosted_execution_is(logical: &str, nonce: &str) -> bool {
    HOSTED_EXECUTIONS
        .lock()
        .get(logical)
        .is_some_and(|(listed, _)| listed == nonce)
}

pub fn hosted_listed_execution(logical: &str) -> Option<String> {
    hosted_listing(logical).map(|(nonce, _)| nonce)
}

pub fn hosted_listing(logical: &str) -> Option<(String, bool)> {
    HOSTED_EXECUTIONS.lock().get(logical).cloned()
}

fn recorded_hosted_source(
    channel: u64,
    logical: &str,
    nonce: &str,
    live: &TuiRuntimeBinding,
) -> Option<binding_events::SourceId> {
    use binding_events::BindingTarget;

    let event = binding_events::binding_events_since(channel, 0)
        .ok()?
        .into_iter()
        .rev()
        .find(|event| {
            event.tmux_session == logical && !matches!(event.new, BindingTarget::Rejected { .. })
        })?;
    let (BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }) = event.new else {
        return None;
    };
    let provider = match live.runtime_kind {
        RuntimeHandoffKind::ClaudeTui => "claude",
        RuntimeHandoffKind::CodexTui => "codex",
        _ => return None,
    };
    (event.execution_nonce.as_deref() == Some(nonce)
        && event.provider == provider
        && live.session_id.as_deref() == Some(source.session_id.as_str())
        && std::path::Path::new(&live.output_path) == source.path)
        .then_some(source)
}

#[cfg(unix)]
pub fn rollback_hosted_reconnect(logical: &str, nonce: &str, channel: u64) {
    let order = hosted_listing_order(logical);
    let _listed = order.lock().unwrap_or_else(|p| p.into_inner());
    let _ = with_tmux_source_authority(logical, |authority| {
        if !hosted_execution_is(logical, nonce) {
            return None;
        }
        withhold_hosted_execution_under_source_authority(authority, nonce);
        let live = match runtime_observation_under_source_authority(authority) {
            RuntimeObservation::Present(live)
            | RuntimeObservation::Withheld(live)
            | RuntimeObservation::Expired(live) => live,
            RuntimeObservation::Missing => return None,
        };
        recorded_hosted_source(channel, logical, nonce, &live)?;
        evict_tmux_mirror_if_current_under_source_authority(authority, Some(&live), Some(channel))
    });
}

pub fn admitted_hosted_source_at(channel: u64, logical: &str, nonce: &str) -> bool {
    use crate::services::tui_prompt_dedupe::binding_events::codex::source_file_matches;

    let order = hosted_listing_order(logical);
    let _listed = order
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    with_tmux_source_authority(logical, |authority| {
        if crate::services::session_host::execution_closing(nonce)
            || !hosted_listing(logical).is_some_and(|(current, yes)| yes && current == nonce)
        {
            return false;
        }
        runtime_binding_for_tmux_session_under_source_authority(authority)
            .and_then(|live| recorded_hosted_source(channel, logical, nonce, &live))
            .is_some_and(|source| source_file_matches(&source))
    })
}

fn hosted_execution_withheld(logical: &str) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Ok(held) = HOOK_REGISTRY.try_with(|registry| registry.withheld(logical)) {
        return held;
    }
    HOSTED_EXECUTIONS.withheld(logical)
}
