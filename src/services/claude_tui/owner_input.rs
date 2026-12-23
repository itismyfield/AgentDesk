//! Only a live owner scope adds payload commits; legacy writers keep their transport unchanged.
use super::{busy_inject::screen::Screen, guarded_outcome, submission_fence};
use crate::services::tui_input::target_epoch::PaneEpoch;
use std::{
    cell::RefCell,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub(crate) fn screen_refusal(
    person: bool,
    session: &str,
    path: &Path,
    pane: Option<&str>,
) -> Option<Screen> {
    use crate::services::claude_tui::{
        busy_inject::screen::ModalScan, dialog::session_dialog_kind,
        startup_dialog::startup_dialog_at_bottom,
    };
    use crate::services::tmux_common::CLAUDE_TUI_READINESS_SCAN_LINES as SCAN_LINES;
    use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
    let pane = pane?;
    let plain = strip_ansi_escape_sequences(pane);
    let root = crate::config::runtime_root();
    let (branch, matched_line) =
        if session_dialog_kind(root.as_deref(), session, path, &plain).is_some() {
            ("session_dialog_kind", "Session paused")
        } else if let Some(line) = startup_dialog_at_bottom(&plain, SCAN_LINES) {
            ("startup_dialog_at_bottom", line)
        } else {
            let controls = ModalScan::Submit.measured_controls(pane);
            if person && !controls.selector {
                return None;
            }
            ("measured_controls", controls.matched_line?)
        };
    Some(Screen::Modal {
        branch,
        matched_line,
    })
}

pub type Commit = Arc<dyn Fn(Option<PaneEpoch>) -> Result<(), String> + Send + Sync>;
pub type Pin = Arc<dyn Fn(Option<PaneEpoch>, String) -> Result<(), String> + Send + Sync>;
pub type Hold = Arc<dyn Fn(serde_json::Value) -> Result<(), String> + Send + Sync>;
pub type Approve = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
#[cfg(unix)]
pub(crate) type PreparationWatch = Box<dyn FnMut() -> Screen + Send>;
struct Scope {
    target: serde_json::Value,
    channel: u64,
    commit: Commit,
    approve: Approve,
    pin: Pin,
    hold: Hold,
    allowed: AtomicBool,
    known_before: AtomicBool,
    person: AtomicBool,
    keyed: AtomicBool,
    /// A stop took the writer token's first-key gate, so no earlier refusal asks for a resend.
    stopped: AtomicBool,
    /// A Herdr user stop closed the input before it began.
    herdr_stop: AtomicBool,
    holder: crate::services::tui_input::writer_lease::Holder,
    /// A Herdr owner's physical writer `socket_path#pane_id`; `target.owner` stays the logical
    /// session history names.
    writer: Mutex<Option<String>>,
    refused: Mutex<Option<submission_fence::PreSubmitPersistenceRefused>>,
    #[cfg(unix)]
    preparation_watch: Mutex<Option<PreparationWatch>>,
}
thread_local! { static CURRENT:RefCell<Option<Arc<Scope>>>=const { RefCell::new(None) }; }
fn current() -> Option<Arc<Scope>> {
    CURRENT.with(|v| v.borrow().clone())
}
#[cfg(unix)]
pub(crate) fn record_preparation_watch(probe: PreparationWatch) {
    if let Some(scope) = current() {
        *scope
            .preparation_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(probe);
    }
}
/// A Herdr user stop closed this attempt's input before any key; its proof names that cause.
pub(crate) fn herdr_input_closed() {
    if let Some(scope) = current() {
        scope.herdr_stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(unix)]
pub fn admit_person() {
    if let Some(scope) = current() {
        scope.person.store(true, Ordering::SeqCst);
    }
}

#[cfg(unix)]
pub(crate) fn person() -> bool {
    current().is_some_and(|scope| scope.person.load(Ordering::SeqCst))
}

pub fn key_attempted() -> Option<bool> {
    Some(current()?.keyed.load(Ordering::SeqCst))
}

pub fn active() -> bool {
    current().is_some()
}
/// The original queue identity stays the same across execution and attempt changes.
pub fn original_identity() -> Option<(u64, u64)> {
    let scope = current()?;
    let identity = &scope.target["_attempt"]["identity"];
    Some((
        identity["primary"].as_u64()?,
        identity["queued_generation"].as_u64()?,
    ))
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadyRefusal {
    /// tmux did not report the physical pane identity.
    PaneUnobserved,
    /// The pinned server, pane, process or known execution is no longer the observed one.
    Target(String),
    /// The physical writer lease or the exact attempt binding was not granted.
    Lease(String),
}

pub fn ready_payload() -> Result<(), ReadyRefusal> {
    let Some(scope) = current() else {
        return Ok(());
    };
    let result = (scope.approve)()
        .map_err(ReadyRefusal::Lease)
        .and_then(|()| scope.ready());
    if let Err(refusal) = &result {
        let reason = match refusal {
            ReadyRefusal::PaneUnobserved => "pane identity unavailable",
            ReadyRefusal::Target(reason) | ReadyRefusal::Lease(reason) => reason,
        };
        scope.refuse(format!("owner_refused: {reason}"));
    }
    result
}

pub fn start_payload() -> Result<(), String> {
    let Some(scope) = current() else {
        return Ok(());
    };
    let result = (scope.commit)(None);
    scope.gate_result(result)
}

pub(crate) fn before_payload() -> Result<(), String> {
    ready_payload().map_err(|refusal| format!("{refusal:?}"))?;
    start_payload()
}

pub fn keyed() {
    if let Some(scope) = current() {
        scope.keyed.store(true, Ordering::SeqCst);
    }
}

/// A stop took the writer token's first-key gate: the attempt settles unconfirmed, never resent.
pub fn stop_took_gate() {
    if let Some(scope) = current() {
        scope.stopped.store(true, Ordering::SeqCst);
    }
}

/// The leaf's typed veto came before any key; a key already sent keeps it from proving unsent,
/// and a refusal the scope already recorded keeps its own reason.
#[cfg(unix)]
pub fn vetoed(reason: &str) {
    if let Some(scope) = current()
        && !scope.keyed.load(Ordering::SeqCst)
        && (scope.refused.lock().unwrap_or_else(|e| e.into_inner())).is_none()
    {
        scope.refuse(format!("vetoed: {reason}"));
    }
}

#[cfg(unix)]
pub fn first_key_held(reason: &str) {
    if let Some(scope) = current() {
        scope.allowed.store(false, Ordering::SeqCst);
        scope.keyed.store(false, Ordering::SeqCst);
    }
    vetoed(reason);
}

/// `None` without an owner on this thread; otherwise whether this owner may write `physical`,
/// holding it for the owner's lifetime. A foreign host or tmux owner fails closed.
pub(crate) fn hold_content(host: &str, physical: &str, key: &str) -> Option<Result<(), String>> {
    let scope = current()?;
    Some(if scope.target["host"] != host {
        Err(format!(
            "owner on {} cannot write {key}",
            scope.target["host"]
        ))
    } else if host != "herdr" || !scope.holds_writer(physical) {
        Err(format!(
            "owner writer {:?} cannot write {key}",
            scope.writer()
        ))
    } else {
        scope.holder.hold(key)
    })
}

/// Couples a Herdr owner to the physical writer its launch or binding observed, once; another
/// writer later is refused. Without an owner it does nothing.
#[cfg(unix)]
pub fn bind_writer(physical: &str) -> Result<(), String> {
    let Some(scope) = current() else {
        return Ok(());
    };
    if scope.target["host"] != "herdr" {
        return Err("only a Herdr owner binds a physical writer".into());
    }
    let mut writer = scope.writer.lock().unwrap_or_else(|e| e.into_inner());
    match writer.as_deref() {
        Some(bound) if bound != physical => Err(format!("writer {bound} cannot become {physical}")),
        Some(_) => Ok(()),
        None => {
            *writer = Some(physical.into());
            Ok(())
        }
    }
}

pub fn payload<R>(send: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    before_payload()?;
    keyed();
    send()
}
impl submission_fence::SubmissionFence for Scope {
    fn before_first_payload(&self) -> Result<(), submission_fence::PreSubmitPersistenceRefused> {
        self.refusal().map_or(Ok(()), Err)
    }
    fn refusal(&self) -> Option<submission_fence::PreSubmitPersistenceRefused> {
        self.refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}
impl guarded_outcome::Owner for Scope {
    fn started(&self) {}
    fn finished(&self, _: &super::host_input::InputRun) {}
    fn preparation_held(&self, hold: &super::input::PreparationHold) {
        if hold.may_requeue() {
            self.known_before.store(true, Ordering::SeqCst);
        }
        let value = serde_json::json!({"target":hold.target,"reason":hold.reason,"phase":format!("{:?}",hold.phase),"detail":hold.detail});
        if let Err(reason) = (self.hold)(value) {
            *self.refused.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(submission_fence::PreSubmitPersistenceRefused { reason });
        }
    }
}
/// Writes the reserved frame as a created execution's first prompt inside the owner's scope.
#[cfg(unix)]
pub type CreatedSubmit =
    Box<dyn FnOnce(String) -> Result<(), guarded_outcome::SubmissionError> + Send>;
/// What the driver observed of the execution it hands over: created now, pending from an earlier
/// launch, or already bound.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lineage {
    Created,
    Replaced {
        previous_nonce: String,
    },
    Pending,
    /// A Claude Pending execution its driver attached after its launch's own logged start, named
    /// by the nonce of the source that attach returned.
    PendingAttached {
        nonce: String,
    },
    Existing,
}
/// The first prompt of an execution this thread's driver observed: its lineage, its own target
/// and source read after the create or attach, its physical writer, and the driver's submit.
#[cfg(unix)]
pub type LaunchHook = Box<
    dyn FnOnce(
        Lineage,
        serde_json::Value,
        serde_json::Value,
        Option<String>,
        CreatedSubmit,
    ) -> Result<(), String>,
>;

#[cfg(unix)]
thread_local! { static LAUNCH: RefCell<Option<LaunchHook>> = const { RefCell::new(None) }; }

/// The owner waiting for the first prompt of the execution this thread's launch creates; `None`
/// leaves the launch's own first prompt as it is.
#[cfg(unix)]
pub fn launch_hook() -> Option<LaunchHook> {
    LAUNCH.with(|hook| hook.borrow_mut().take())
}

/// Refuses a write that is not the created execution's first prompt while an owner waits for it.
#[cfg(unix)]
pub(crate) fn launch_refuses_live() -> Result<(), String> {
    match LAUNCH.with(|hook| hook.borrow().is_some()) {
        true => Err("owner launch: a live session takes no first prompt".into()),
        false => Ok(()),
    }
}

#[cfg(unix)]
pub fn install_launch(hook: LaunchHook) -> LaunchGuard {
    LAUNCH.with(|slot| *slot.borrow_mut() = Some(hook));
    LaunchGuard
}

/// Records the execution a restart greeting's launch is about to create, before its row or pane.
#[cfg(unix)]
pub type Successor = Box<dyn Fn(&str) -> Result<(), String> + Send>;
#[cfg(unix)]
thread_local! { static SUCCESSOR: RefCell<Option<Successor>> = const { RefCell::new(None) }; }

/// Asks `record` on every launch of this thread until the launch guard drops.
#[cfg(unix)]
pub fn install_successor(record: Successor) {
    SUCCESSOR.with(|slot| *slot.borrow_mut() = Some(record));
}

/// Records `nonce` as the successor of the greeting this thread launches; other launches pass.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn record_successor_for_test(nonce: &str) -> Result<(), String> {
    record_successor(nonce)
}

#[cfg(unix)]
pub(crate) fn record_successor(nonce: &str) -> Result<(), String> {
    SUCCESSOR.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or(Ok(()), |record| record(nonce))
    })
}
#[cfg(unix)]
pub struct LaunchGuard;
#[cfg(unix)]
impl LaunchGuard {
    /// A driver that ended well without handing its first prompt over wrote nothing owned.
    pub fn finish<E>(self, driven: Result<(), E>, not_owned: impl FnOnce() -> E) -> Result<(), E> {
        match driven {
            Ok(()) if LAUNCH.with(|hook| hook.borrow().is_some()) => Err(not_owned()),
            other => other,
        }
    }
}
#[cfg(unix)]
impl Drop for LaunchGuard {
    fn drop(&mut self) {
        LAUNCH.with(|slot| *slot.borrow_mut() = None);
        SUCCESSOR.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn capture_scope<R>(
    provider: String,
    target: serde_json::Value,
    channel: u64,
    commit: Commit,
    pin: Pin,
    hold: Hold,
    run: impl FnOnce() -> R,
) -> (R, Option<NotSentProof>) {
    let approve: Approve = Arc::new(|| Ok(()));
    capture_owner_scope(provider, target, channel, (commit, approve), pin, hold, run)
}

#[cfg(unix)]
pub fn capture_owner_scope<R>(
    _provider: String,
    target: serde_json::Value,
    channel: u64,
    (commit, approve): (Commit, Approve),
    pin: Pin,
    hold: Hold,
    run: impl FnOnce() -> R,
) -> (R, Option<NotSentProof>) {
    struct Restore(Option<Arc<Scope>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|v| *v.borrow_mut() = self.0.take());
        }
    }
    let scope = Arc::new(Scope {
        target,
        channel,
        commit,
        approve,
        pin,
        hold,
        allowed: AtomicBool::new(false),
        known_before: AtomicBool::new(false),
        person: AtomicBool::new(false),
        keyed: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        herdr_stop: AtomicBool::new(false),
        holder: Default::default(),
        writer: Mutex::new(None),
        refused: Mutex::new(None),
        preparation_watch: Mutex::new(None),
    });
    let _restore = Restore(CURRENT.with(|v| v.replace(Some(scope.clone()))));
    let result = submission_fence::with_scope(Some(scope.clone()), || {
        guarded_outcome::with_owner(Some(scope.clone()), run)
    });
    // A stop that took the writer's gate outranks any refusal recorded before it.
    let known_before =
        scope.known_before.load(Ordering::SeqCst) && !scope.stopped.load(Ordering::SeqCst);
    let proof = (!scope.allowed.load(Ordering::SeqCst)
        && !scope.keyed.load(Ordering::SeqCst)
        && known_before)
        .then(|| scope.target.get("_attempt").cloned())
        .flatten()
        .map(|attempt| NotSentProof {
            channel: scope.channel,
            preparation_watch: scope
                .preparation_watch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .map(|probe| (scope.channel, probe)),
            attempt,
            herdr_stop: scope.herdr_stop.load(Ordering::SeqCst),
            reason: scope
                .refused
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map_or_else(
                    || "preparation held before payload".into(),
                    |e| e.reason.clone(),
                ),
        });
    (result, proof)
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn with_scope<R>(
    provider: String,
    target: serde_json::Value,
    channel: u64,
    commit: Commit,
    pin: Pin,
    hold: Hold,
    run: impl FnOnce() -> R,
) -> R {
    capture_scope(provider, target, channel, commit, pin, hold, run).0
}

impl Scope {
    fn gate_result(&self, result: Result<(), String>) -> Result<(), String> {
        match &result {
            Ok(()) => {
                self.allowed.store(true, Ordering::SeqCst);
            }
            Err(reason) => self.refuse(reason.clone()),
        }
        result
    }
    fn refuse(&self, reason: String) {
        self.known_before.store(true, Ordering::SeqCst);
        *self.refused.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(submission_fence::PreSubmitPersistenceRefused { reason });
    }
    fn writer(&self) -> Option<String> {
        self.writer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Whether this Herdr owner writes `physical`; an owner its launch bound to no pane takes
    /// the pane of its first content write and no other after it.
    fn holds_writer(&self, physical: &str) -> bool {
        let mut writer = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        writer.get_or_insert_with(|| physical.into()) == physical
    }
    fn ready(&self) -> Result<(), ReadyRefusal> {
        if self.target["host"] != "herdr" {
            return Err(ReadyRefusal::Target("owner is not Herdr".into()));
        }
        let physical = self.writer().unwrap_or_else(|| {
            let (root, owner) = (&self.target["root"], &self.target["owner"]);
            format!(
                "{}#{}",
                root.as_str().unwrap_or(""),
                owner.as_str().unwrap_or("")
            )
        });
        (self.pin)(None, format!("herdr:{physical}")).map_err(ReadyRefusal::Lease)
    }
}
pub struct NotSentProof {
    #[cfg(unix)]
    preparation_watch: Option<(u64, PreparationWatch)>,
    attempt: serde_json::Value,
    channel: u64,
    herdr_stop: bool,
    reason: String,
}
impl NotSentProof {
    pub fn channel(&self) -> u64 {
        self.channel
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Whether a Herdr user stop, not a refusal, kept every key back.
    pub fn herdr_user_stop(&self) -> bool {
        self.herdr_stop
    }
    #[cfg(unix)]
    pub fn take_preparation_watch(&mut self) -> Option<(u64, PreparationWatch)> {
        self.preparation_watch.take()
    }
    pub fn matches_attempt(&self, key: &serde_json::Value) -> bool {
        self.attempt == *key
    }

    pub fn into_reason(self, key: &serde_json::Value) -> Result<String, String> {
        if !self.matches_attempt(key) {
            return Err("NotSent proof belongs to another attempt".into());
        }
        Ok(self.reason)
    }
}

/// Reads the staged policy before an input entry can change custody.
pub fn pre_key_hold_enabled(channel: u64) -> bool {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    if let Some(enabled) = PRE_KEY_HOLD_TEST_SETTINGS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&channel)
        .and_then(|settings| settings.queue_owner_pre_key_hold_enabled)
    {
        return enabled;
    }
    let _ = channel;
    crate::config::snapshot()
        .and_then(|config| config.runtime.queue_owner_pre_key_hold_enabled)
        .unwrap_or_default()
}

#[cfg(unix)]
pub(crate) fn scope_pre_key_hold_enabled() -> bool {
    current().is_some_and(|scope| pre_key_hold_enabled(scope.channel))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
static PRE_KEY_HOLD_TEST_SETTINGS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<u64, crate::config::RuntimeSettingsConfig>>,
> = std::sync::LazyLock::new(Mutex::default);

/// Enables the staged policy for one test channel, including its actor and leaf threads.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn force_pre_key_hold_for_test(channel: u64) -> impl Drop {
    struct Reset(u64);
    impl Drop for Reset {
        fn drop(&mut self) {
            PRE_KEY_HOLD_TEST_SETTINGS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&self.0);
        }
    }
    let settings = crate::config::RuntimeSettingsConfig {
        queue_owner_pre_key_hold_enabled: Some(true),
        ..Default::default()
    };
    let previous = PRE_KEY_HOLD_TEST_SETTINGS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(channel, settings);
    assert!(previous.is_none());
    Reset(channel)
}

#[cfg(unix)]
pub(crate) fn dispatch_owned_or_direct<A, R>(
    arg: A,
    owned: impl FnOnce(LaunchHook, A) -> R,
    direct: impl FnOnce(A) -> R,
) -> R {
    match launch_hook() {
        Some(hook) => owned(hook, arg),
        None => direct(arg),
    }
}
#[cfg(unix)]
pub(crate) fn run_owned_hook<T: Send + 'static>(
    hook: LaunchHook,
    lineage: Lineage,
    target: serde_json::Value,
    source: serde_json::Value,
    fence: Option<String>,
    missing: &'static str,
    effect: impl FnOnce(String, &mut Option<T>) -> Result<(), guarded_outcome::SubmissionError>
    + Send
    + 'static,
) -> Result<T, String> {
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let ticket = slot.clone();
    hook(
        lineage,
        target,
        source,
        fence,
        Box::new(move |frame| {
            let mut value = None;
            let result = effect(frame, &mut value);
            *ticket.lock().unwrap_or_else(|e| e.into_inner()) = value;
            result
        }),
    )?;
    slot.lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or_else(|| missing.to_string())
}
#[cfg(unix)]
pub(crate) fn run_herdr_hook<T: Send + 'static>(
    hook: LaunchHook,
    lineage: Lineage,
    target: serde_json::Value,
    source: serde_json::Value,
    fence: String,
    effect: impl FnOnce(String) -> Result<T, guarded_outcome::SubmissionError> + Send + 'static,
) -> Result<T, String> {
    run_owned_hook(
        hook,
        lineage,
        target,
        source,
        Some(fence),
        "herdr turn: the owner submitted without a ticket",
        move |frame, ticket| {
            *ticket = Some(effect(frame)?);
            Ok(())
        },
    )
}
