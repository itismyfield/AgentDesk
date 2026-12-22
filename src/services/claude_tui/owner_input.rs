//! Only a live owner scope adds payload commits; legacy writers keep their transport unchanged.
use super::{guarded_outcome, submission_fence};
#[cfg(unix)]
mod cold_pane;
use crate::services::tui_input::target_epoch::PaneEpoch;
#[cfg(unix)]
pub(crate) use cold_pane::with_first_prompt;
use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub type Commit = Arc<dyn Fn(Option<PaneEpoch>) -> Result<(), String> + Send + Sync>;
pub type Pin = Arc<dyn Fn(Option<PaneEpoch>, String) -> Result<(), String> + Send + Sync>;
pub type Hold = Arc<dyn Fn(serde_json::Value) -> Result<(), String> + Send + Sync>;
pub type Approve = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
#[cfg(unix)]
pub(crate) type PreparationWatch = Box<dyn FnMut() -> super::busy_inject::Screen + Send>;
struct Scope {
    pub provider: String,
    target: serde_json::Value,
    channel: u64,
    commit: Commit,
    approve: Approve,
    pin: Pin,
    hold: Hold,
    allowed: AtomicBool,
    known_before: AtomicBool,
    keyed: AtomicBool,
    cold_pane_held: AtomicBool,
    /// A stop took the writer token's first-key gate, so no earlier refusal asks for a resend.
    stopped: AtomicBool,
    /// A Herdr user stop closed the input before it began.
    herdr_stop: AtomicBool,
    holder: crate::services::tui_input::writer_lease::Holder,
    /// A Herdr owner's physical writer `socket_path#pane_id`; `target.owner` stays the logical
    /// session history names.
    writer: Mutex<Option<String>>,
    #[cfg(unix)]
    epoch: Mutex<Option<crate::services::tui_input::target_epoch::LiveEpoch>>,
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

pub(crate) fn epoch() -> Option<PaneEpoch> {
    #[cfg(unix)]
    return current().and_then(|s| {
        s.epoch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|e| e.record())
    });
    #[cfg(not(unix))]
    None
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
            ReadyRefusal::PaneUnobserved => {
                #[cfg(unix)]
                cold_pane::first_key_unobserved(&scope);
                "pane identity unavailable"
            }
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
    let result = (scope.commit)(epoch());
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

/// The text never became a tmux buffer, so no key followed.
pub(crate) fn load_failed() {
    if let Some(scope) = current() {
        scope.refuse("load_failed".into());
    }
}

/// Whether this scope's leaf was refused because its text never became a tmux buffer.
pub(crate) fn buffer_failed() -> bool {
    current().is_some_and(|scope| {
        let refused = scope.refused.lock().unwrap_or_else(|e| e.into_inner());
        refused.as_ref().is_some_and(|r| r.reason == "load_failed")
    })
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
    } else if host == "tmux" && scope.target["owner"] != physical {
        Err(format!(
            "owner {} cannot write {key}",
            scope.target["owner"]
        ))
    } else if host == "herdr" && !scope.holds_writer(physical) {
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

/// The pinned pane id and the identity condition the tmux server checks atomically around an
/// owner paste or Enter; `None` leaves the command as main runs it.
pub(crate) fn pinned() -> Result<Option<(String, String)>, String> {
    let Some(scope) = current() else {
        return Ok(None);
    };
    if scope.target["host"] != "tmux" {
        return Ok(None);
    }
    let owner = scope.target["owner"].as_str().ok_or("missing owner")?;
    let pane = epoch().ok_or("epoch not observed")?.physical[3].clone();
    Ok(Some((pane, condition(owner, "1")?)))
}
pub fn payload<R>(send: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    before_payload()?;
    keyed();
    send()
}
#[cfg(unix)]
pub fn observe_pin(
    session: &str,
    pin: &crate::services::tui_input::submission_tmux::guarded::PaneIdentity,
) -> Result<(), String> {
    let Some(scope) = current() else {
        return Ok(());
    };
    if scope.target["owner"] != session {
        return Err("foreign pane owner".into());
    }
    let live = crate::services::tui_input::target_epoch::LiveEpoch::observe(
        &scope.provider,
        &scope.target,
        pin,
    )?;
    let record = live.record();
    let mut epoch = scope.epoch.lock().unwrap_or_else(|e| e.into_inner());
    if epoch.as_ref().is_some_and(|old| old.record() != record) {
        return Err("epoch changed during effect".into());
    }
    (scope.pin)(Some(record.clone()), pin_key(&record)?)?;
    *epoch = Some(live);
    Ok(())
}
pub(crate) fn condition(session: &str, previous: &str) -> Result<String, String> {
    let Some(scope) = current() else {
        return Ok(previous.into());
    };
    #[cfg(unix)]
    {
        scope
            .epoch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .ok_or("epoch not observed")?
            .condition(session, previous)
    }
    #[cfg(not(unix))]
    {
        let _ = (scope, session);
        Err("live epoch unsupported".into())
    }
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
    fn idle_stash_context(&self) -> Option<submission_fence::IdleStashContext> {
        Some(submission_fence::IdleStashContext {
            channel: self.channel,
            target: self.target["owner"].as_str()?.into(),
            available: self.target["host"] == "tmux",
        })
    }
    fn idle_stash_admits(&self, target: &str) -> bool {
        if self.target["owner"] != target {
            return false;
        }
        #[cfg(unix)]
        if epoch().is_none() {
            let Some(pin) =
                crate::services::tui_input::submission_tmux::guarded::PaneIdentity::observe(target)
            else {
                return false;
            };
            if observe_pin(target, &pin).is_err() {
                return false;
            }
        }
        epoch().is_some()
    }
    fn claim_idle_stash(
        &self,
        target: &str,
    ) -> Result<(), submission_fence::PreSubmitPersistenceRefused> {
        if self.target["owner"] != target {
            return Err(submission_fence::PreSubmitPersistenceRefused {
                reason: "foreign stash target".into(),
            });
        }
        self.before_first_payload()
    }
}
impl guarded_outcome::Owner for Scope {
    fn started(&self) {}
    fn finished(&self, _: &super::host_input::InputRun) {}
    fn preparation_held(&self, hold: &super::input::PreparationHold) {
        if hold.may_requeue() {
            self.known_before.store(true, Ordering::SeqCst);
        }
        let value = serde_json::json!({"target":hold.target,"reason":hold.reason,"phase":format!("{:?}",hold.phase),"detail":hold.detail,"epoch":epoch()});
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
mod owned_launch {
    use super::*;

    /// A driver's first prompt either failed before the owner took it, as any launch failure, or was
    /// settled by the owner, which leaves no observer, resend or teardown to the driver.
    #[derive(Debug)]
    pub enum OwnedLaunch {
        Before(guarded_outcome::SubmissionError),
        Settled(String),
    }
}

#[cfg(unix)]
#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use owned_launch::OwnedLaunch;
#[cfg(unix)]
#[cfg(any(test, feature = "test-support"))]
pub use owned_launch::OwnedLaunch;
#[cfg(unix)]
impl From<guarded_outcome::SubmissionError> for OwnedLaunch {
    fn from(error: guarded_outcome::SubmissionError) -> Self {
        Self::Before(error)
    }
}
#[cfg(unix)]
impl From<String> for OwnedLaunch {
    fn from(error: String) -> Self {
        Self::Before(error.into())
    }
}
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

/// The created tmux execution's target, read from its spawn marker and binding context as the
/// owner's live epoch reads them.
#[cfg(unix)]
pub fn created_tmux_target(provider: &str, session: &str) -> Result<serde_json::Value, String> {
    use crate::services::tui_prompt_dedupe::binding_context::{self, SpawnNonceMarker};
    let SpawnNonceMarker::Known(nonce) = binding_context::observe_spawn_nonce_marker(session)
    else {
        return Err("created session has no known spawn nonce".into());
    };
    let context = binding_context::execution_context(provider, &nonce)?;
    if context.tmux_session != session {
        return Err("created session names another execution".into());
    }
    Ok(serde_json::json!({"host":"tmux","owner":session,
        "root":context.owner_runtime_root,"execution_nonce":nonce}))
}

/// Hands this thread's next created first prompt to `hook` until the guard drops.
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
    provider: String,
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
        provider,
        target,
        channel,
        commit,
        approve,
        pin,
        hold,
        allowed: AtomicBool::new(false),
        known_before: AtomicBool::new(false),
        keyed: AtomicBool::new(false),
        cold_pane_held: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        herdr_stop: AtomicBool::new(false),
        holder: Default::default(),
        writer: Mutex::new(None),
        epoch: Mutex::new(None),
        refused: Mutex::new(None),
        preparation_watch: Mutex::new(None),
    });
    let _restore = Restore(CURRENT.with(|v| v.replace(Some(scope.clone()))));
    if scope.target["host"] == "tmux"
        && let Some(session) = scope.target["owner"].as_str()
    {
        let key = crate::services::tui_input::writer_lease::key("tmux", session);
        let _ = scope.holder.hold(&key);
    }
    if scope.target["host"] == "tmux"
        && let Some(session) = scope.target["owner"].as_str()
        && let Some(pin) =
            crate::services::tui_input::submission_tmux::guarded::PaneIdentity::observe(session)
    {
        let _ = observe_pin(session, &pin);
    }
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
            cold_pane_held: scope.cold_pane_held.load(Ordering::SeqCst),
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

pub(crate) fn argv_payload<R>(
    context: &crate::services::tui_prompt_dedupe::binding_context::BindingContext,
    send: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    crate::services::tui_input::writer_lease::admits("tmux", &context.tmux_session)?;
    if let Some(scope) = current() {
        if context.provider != "codex"
            || scope.provider != "codex"
            || scope.target["host"] != "tmux"
            || scope.target["execution_nonce"] != context.execution_nonce
            || scope.target["owner"] != context.tmux_session
            || scope.target["root"] != context.owner_runtime_root
        {
            return Err("foreign argv execution".into());
        }
        scope.gate_result((scope.commit)(None))?;
    }
    send()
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
        if self.target["host"] != "tmux" {
            // Before any content names its pane, the owner pins its own target, never all Herdr.
            let physical = self.writer().unwrap_or_else(|| {
                let (root, owner) = (&self.target["root"], &self.target["owner"]);
                format!(
                    "{}#{}",
                    root.as_str().unwrap_or(""),
                    owner.as_str().unwrap_or("")
                )
            });
            return (self.pin)(None, format!("herdr:{physical}")).map_err(ReadyRefusal::Lease);
        }
        #[cfg(unix)]
        {
            let owner = self.target["owner"].as_str().unwrap_or_default();
            let observed =
                crate::services::tui_input::submission_tmux::guarded::PaneIdentity::observe(owner)
                    .ok_or(ReadyRefusal::PaneUnobserved)?;
            let live = crate::services::tui_input::target_epoch::LiveEpoch::observe(
                &self.provider,
                &self.target,
                &observed,
            )
            .map_err(ReadyRefusal::Target)?
            .record();
            if epoch().as_ref() != Some(&live) {
                return Err(ReadyRefusal::Target("pinned pane identity changed".into()));
            }
            let key = pin_key(&live).map_err(ReadyRefusal::Lease)?;
            (self.pin)(Some(live), key).map_err(ReadyRefusal::Lease)
        }
        #[cfg(not(unix))]
        Err(ReadyRefusal::Target("live epoch unsupported".into()))
    }
}
#[cfg(unix)]
fn pin_key(record: &PaneEpoch) -> Result<String, String> {
    serde_json::to_string(&(
        &record.host,
        &record.endpoint,
        &record.physical[0],
        &record.physical[3],
        &record.physical[4],
    ))
    .map_err(|e| e.to_string())
}
pub struct NotSentProof {
    #[cfg(unix)]
    preparation_watch: Option<(u64, PreparationWatch)>,
    attempt: serde_json::Value,
    channel: u64,
    cold_pane_held: bool,
    herdr_stop: bool,
    reason: String,
}
impl NotSentProof {
    pub fn channel(&self) -> u64 {
        self.channel
    }

    pub fn cold_pane_held(&self) -> bool {
        self.cold_pane_held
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
    let effect = herdr_effect(effect);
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

#[cfg(unix)]
pub(crate) fn herdr_effect<T>(effect: impl FnOnce(String) -> T) -> impl FnOnce(String) -> T {
    use crate::services::herdr_launch::clear_epoch;
    let scope = clear_epoch::current();
    move |frame| {
        let guard = clear_epoch::install(scope);
        let value = effect(frame);
        drop(guard);
        value
    }
}
