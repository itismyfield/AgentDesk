//! Authorized destructive cleanup for cancellation tokens.
//!
//! The session slot guard obtained here is deliberately retained across every
//! destructive primitive. A newer Claude incarnation must publish into the
//! same slot before it can become reachable, so it cannot appear between the
//! generation check and a kill.

use super::authority::{
    self, KillAuthorization, KillAuthorizationState, SessionKillGuard, TmuxBinding,
};
use super::target::CapturedProcess;
use crate::services::provider::CancelToken;
use std::sync::atomic::Ordering;

/// Cleanup intent for a managed tmux turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TmuxCleanupIntent {
    PreserveSession,
    /// A PID-only escalation; it must not consume the tmux-name claim.
    PidOnly,
    CleanupSession,
}

/// One authorized cleanup request. Callers must not compose PID and tmux kills.
#[derive(Clone, Debug)]
pub struct CleanupRequest {
    pub cancel_source: String,
    pub intent: TmuxCleanupIntent,
    pub termination_reason: Option<&'static str>,
    pub hard_stop_target: Option<CapturedProcess>,
}

/// The binding a stop decided on; a destructive cleanup kills only while the token still names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectedBinding<'a> {
    /// The stop's own target: its `.host_kind` marker must still admit tmux.
    Decided(Option<&'a str>),
    /// A force-kill verdict's session, whose host, marker included, that verdict already read.
    Approved(Option<&'a str>),
}

impl<'a> ExpectedBinding<'a> {
    fn name(self) -> Option<&'a str> {
        match self {
            Self::Decided(name) | Self::Approved(name) => name,
        }
    }
}

/// Why a destructive cleanup of `name` kills nothing: the binding moved off `expected`, or its
/// host marker is not tmux. A force-kill's verdict judged the host once, so only others read it.
fn host_refusal(name: Option<&str>, expected: Option<ExpectedBinding<'_>>) -> Option<String> {
    if expected.is_some_and(|expected| expected.name() != name) {
        return Some("binding moved".into());
    }
    name.map(|_| "named execution requires its own host authority".into())
}

/// Observable result of a cleanup request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupOutcome {
    pub(crate) authorization: KillAuthorizationState,
    pub(crate) pid_killed: bool,
    pub(crate) retry_pid_cleanup: bool,
    pub(crate) tmux_killed: bool,
    pub(crate) duplicate: bool,
    pub(crate) termination_recorded: bool,
    /// No claim was taken: the binding is not a confirmed legacy tmux one.
    pub host_refused: bool,
}

impl CleanupOutcome {
    pub fn termination_confirmed(self) -> bool {
        self.termination_recorded
    }
}

impl CancelToken {
    /// Whether a forced stop was admitted; a cancel cause alone never sets it.
    pub(crate) fn termination_requested(&self) -> bool {
        self.termination_requested.load(Ordering::Acquire)
    }

    /// Records a forced stop ahead of its cancel, so the turn never ends on a plain cancel;
    /// a stale generation or a refused or moved host records nothing.
    pub fn intend_termination(&self, expected: Option<ExpectedBinding<'_>>) {
        let binding = self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let stale = matches!(
            authority::authorize(binding.as_ref()),
            KillAuthorization::Stale { .. }
        );
        if !stale && host_refusal(binding.as_ref().map(TmuxBinding::name), expected).is_none() {
            self.termination_requested.store(true, Ordering::Release);
        }
    }

    /// Execute all token-owned destructive cleanup behind one generation fence.
    pub fn request_cleanup(&self, request: CleanupRequest) -> CleanupOutcome {
        self.request_cleanup_inner(request, None)
    }

    /// As [`Self::request_cleanup`], with no PID or tmux kill unless the binding still
    /// names `expected`, the target a stop decided on.
    pub fn request_cleanup_expecting(
        &self,
        request: CleanupRequest,
        expected: ExpectedBinding<'_>,
    ) -> CleanupOutcome {
        self.request_cleanup_inner(request, Some(expected))
    }

    fn request_cleanup_inner(
        &self,
        request: CleanupRequest,
        expected: Option<ExpectedBinding<'_>>,
    ) -> CleanupOutcome {
        #[cfg(any(test, feature = "test-support"))]
        REQUESTED_INTENTS.with(|intents| intents.borrow_mut().push(request.intent));
        self.publish_cancel_if_source_absent(request.cancel_source.clone());

        let binding = self
            .tmux_binding
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let authorization = authority::authorize(binding.as_ref());

        match authorization {
            KillAuthorization::Stale {
                token_generation,
                registry_generation,
            } => {
                tracing::warn!(
                    token_generation,
                    registry_generation,
                    cancel_source = request.cancel_source,
                    "skip cancellation cleanup for stale Claude generation"
                );
                CleanupOutcome {
                    authorization: KillAuthorizationState::Stale,
                    pid_killed: false,
                    retry_pid_cleanup: false,
                    tmux_killed: false,
                    duplicate: false,
                    termination_recorded: false,
                    host_refused: false,
                }
            }
            KillAuthorization::Current(guard) => self.request_cleanup_authorized(
                request,
                binding,
                expected,
                KillAuthorizationState::Current,
                Some(guard),
            ),
            KillAuthorization::Unregistered => {
                tracing::debug!(
                    cancel_source = request.cancel_source,
                    "cancellation cleanup has no managed generation; preserving fail-open behavior"
                );
                self.request_cleanup_authorized(
                    request,
                    binding,
                    expected,
                    KillAuthorizationState::Unregistered,
                    None,
                )
            }
        }
    }

    fn request_cleanup_authorized(
        &self,
        request: CleanupRequest,
        binding: Option<TmuxBinding>,
        expected: Option<ExpectedBinding<'_>>,
        authorization: KillAuthorizationState,
        guard: Option<SessionKillGuard>,
    ) -> CleanupOutcome {
        // `guard` intentionally remains live through this function. Do not call a
        // public cleanup/bind API from here: those APIs can try to lock this slot.
        let _guard = guard;
        let name = binding.as_ref().map(TmuxBinding::name);
        // Checked before either claim, so a refused host leaves both kills untaken.
        let destructive = !matches!(request.intent, TmuxCleanupIntent::PreserveSession);
        let refusal = destructive.then(|| host_refusal(name, expected)).flatten();
        if refusal.is_some() {
            let source = &request.cancel_source;
            tracing::warn!(?name, ?expected, ?refusal, %source, "cleanup refused before any kill");
            return CleanupOutcome {
                authorization,
                pid_killed: false,
                retry_pid_cleanup: false,
                tmux_killed: false,
                duplicate: false,
                termination_recorded: false,
                host_refused: true,
            };
        }
        if destructive {
            self.termination_requested.store(true, Ordering::Release);
        }
        let mut pid_killed = false;
        let mut retry_pid_cleanup = false;
        let mut pid_claimed = false;

        if matches!(
            request.intent,
            TmuxCleanupIntent::PidOnly | TmuxCleanupIntent::CleanupSession
        ) {
            // Detaching a child waits for any PID dispatch before its owner reaps it.
            let child = self
                .child_pid
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(target) = child.as_ref().or(request.hard_stop_target.as_ref()) {
                // A claim is consumed only when this request actually dispatches its
                // PID primitive. In particular, an early watchdog with no target must
                // not prevent a later CleanupSession from claiming a newly bound PID.
                let identity_allows_dispatch = target.identity.map_or_else(
                    || child.as_ref().is_some(),
                    |identity| identity.matches(target.pid),
                );
                if identity_allows_dispatch {
                    pid_claimed = self
                        .pid_kill_claim
                        .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok();
                    if pid_claimed {
                        pid_killed = self.kill_pid_tree_guarded(target);
                        if !pid_killed {
                            self.pid_kill_claim.store(0, Ordering::Release);
                            pid_claimed = false;
                            retry_pid_cleanup = true;
                        }
                    }
                } else {
                    tracing::debug!(
                        pid = target.pid,
                        has_identity = target.identity.is_some(),
                        "skip cancellation PID kill because captured identity is absent or no longer matches"
                    );
                }
            }
        }

        CleanupOutcome {
            authorization,
            pid_killed,
            retry_pid_cleanup,
            tmux_killed: false,
            duplicate: matches!(request.intent, TmuxCleanupIntent::CleanupSession)
                && !pid_claimed,
            termination_recorded: pid_killed && request.termination_reason.is_some(),
            host_refused: false,
        }
    }

    fn kill_pid_tree_guarded(&self, target: &CapturedProcess) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if !REAL_PID_KILL.with(std::cell::Cell::get) {
            let barriers = PID_DISPATCH_BARRIERS.lock().unwrap().clone();
            if let Some((entered, release)) = barriers {
                entered.wait();
                release.wait();
            }
            PID_KILL_DISPATCHES.fetch_add(1, Ordering::Relaxed);
            return PID_KILL_SUCCEEDS.load(Ordering::Relaxed);
        }
        // Read while the wrapper still owns them: once it dies they belong to init.
        let cli_groups = crate::services::session_backend::owned_cli_groups(target.pid);
        let killed = match target.identity {
            Some(identity) => {
                crate::services::process::kill_pid_tree_if_identity_matches(target.pid, identity)
            }
            // A current-generation cleanup must retain legacy PID delivery when
            // registration could not capture a platform identity baseline. The
            // generation slot still fences another managed incarnation; this is
            // deliberately distinct from an identity mismatch, which is skipped.
            None => {
                crate::services::process::kill_pid_tree(target.pid);
                true
            }
        };
        for (pid, identity) in cli_groups {
            crate::services::process::kill_pid_tree_if_identity_matches(pid, identity);
        }
        killed
    }

}

#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicBool;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicUsize;
#[cfg(any(test, feature = "test-support"))]
static PID_KILL_DISPATCHES: AtomicUsize = AtomicUsize::new(0);
#[cfg(any(test, feature = "test-support"))]
static PID_KILL_SUCCEEDS: AtomicBool = AtomicBool::new(true);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static REQUESTED_INTENTS: std::cell::RefCell<Vec<TmuxCleanupIntent>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static REAL_PID_KILL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn real_pid_kill_enabled_for_test() -> bool {
    REAL_PID_KILL.with(std::cell::Cell::get)
}

/// Runs `test` with this thread's PID kills sent for real instead of counted.
#[cfg(any(test, feature = "test-support"))]
pub fn with_real_pid_kill<T>(test: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            REAL_PID_KILL.set(self.0);
        }
    }
    let _restore = Restore(REAL_PID_KILL.replace(true));
    test()
}

/// The intents this thread has requested since the last call.
#[cfg(any(test, feature = "test-support"))]
pub fn take_requested_intents_for_test() -> Vec<TmuxCleanupIntent> {
    REQUESTED_INTENTS.with(|intents| std::mem::take(&mut *intents.borrow_mut()))
}

#[cfg(any(test, feature = "test-support"))]
pub fn pid_kill_dispatches_for_test() -> usize {
    PID_KILL_DISPATCHES.load(Ordering::Relaxed)
}

#[cfg(any(test, feature = "test-support"))]
pub fn tmux_kill_dispatches_for_test() -> usize {
    0
}

#[cfg(test)]
pub(crate) fn set_pid_kill_succeeds_for_test(succeeds: bool) {
    PID_KILL_SUCCEEDS.store(succeeds, Ordering::Relaxed);
}

#[cfg(any(test, feature = "test-support"))]
static PID_DISPATCH_BARRIERS: std::sync::Mutex<
    Option<(
        std::sync::Arc<std::sync::Barrier>,
        std::sync::Arc<std::sync::Barrier>,
    )>,
> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
pub fn with_executor_dispatch_seam(test: impl FnOnce()) {
    use std::sync::{Mutex, OnceLock};

    static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _lock = TEST_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    PID_KILL_DISPATCHES.store(0, Ordering::Relaxed);
    PID_KILL_SUCCEEDS.store(true, Ordering::Relaxed);
    test();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::provider::ProviderKind;

    fn request(intent: TmuxCleanupIntent) -> CleanupRequest {
        CleanupRequest {
            cancel_source: "test".to_string(),
            intent,
            termination_reason: None,
            hard_stop_target: None,
        }
    }

    fn with_seam(test: impl FnOnce()) {
        with_executor_dispatch_seam(test);
    }

    fn bind(token: &CancelToken, name: &str) {
        *token.tmux_binding.lock().unwrap() = authority::publish(
            ProviderKind::Claude,
            name,
            token.claude_interrupt_generation,
        );
    }

    #[cfg(unix)]
    #[test]
    fn child_detach_and_reap_wait_for_inflight_pid_dispatch() {
        with_seam(|| {
            use crate::services::process::{
                configure_child_process_group, stream_child::StreamChild,
            };
            use std::sync::{Arc, Barrier, mpsc};
            let token = Arc::new(CancelToken::new());
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "exit 7"]);
            configure_child_process_group(&mut command);
            let mut child = command.spawn().unwrap();
            let mut exited: libc::siginfo_t = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe {
                    libc::waitid(
                        libc::P_PID,
                        child.id() as libc::id_t,
                        &mut exited,
                        libc::WEXITED | libc::WNOWAIT,
                    )
                },
                0
            );
            token.store_child_pid_without_identity_for_test(child.id());
            let mut lifecycle = StreamChild::new(&child, Some(token.clone()), None);
            let entered = Arc::new(Barrier::new(2));
            let release = Arc::new(Barrier::new(2));
            *PID_DISPATCH_BARRIERS.lock().unwrap() = Some((entered.clone(), release.clone()));
            let dispatch_token = token.clone();
            let dispatch = std::thread::spawn(move || {
                dispatch_token.request_cleanup(request(TmuxCleanupIntent::PidOnly))
            });
            entered.wait();
            let held = token.child_pid.try_lock().is_err();
            let (started_tx, started_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let reap = std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                let status = lifecycle.wait(&mut child).unwrap();
                done_tx.send(status).unwrap();
            });
            started_rx.recv().unwrap();
            let completed_while_dispatch_blocked = done_rx.try_recv().ok();
            release.wait();
            assert!(dispatch.join().unwrap().pid_killed);
            reap.join().unwrap();
            *PID_DISPATCH_BARRIERS.lock().unwrap() = None;
            assert!(held, "PID dispatch must retain the registration fence");
            assert!(completed_while_dispatch_blocked.is_none());
            assert_eq!(done_rx.recv().unwrap().code(), Some(7));
            assert_eq!(token.child_pid_value(), None);
            token.pid_kill_claim.store(0, Ordering::Release);
            let before = PID_KILL_DISPATCHES.load(Ordering::Relaxed);
            token.request_cleanup(request(TmuxCleanupIntent::PidOnly));
            assert_eq!(
                PID_KILL_DISPATCHES.load(Ordering::Relaxed),
                before,
                "late cancel must not signal a reaped child"
            );
        });
    }

    #[test]
    fn old_child_detach_preserves_successor_registration() {
        with_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid_without_identity_for_test(42);
            token.clear_child_pid_if_matches(41);
            assert_eq!(token.child_pid_value(), Some(42));
            token.clear_child_pid_if_matches(42);
            assert_eq!(token.child_pid_value(), None);
        });
    }

    #[test]
    fn pid_only_without_target_does_not_consume_claim() {
        with_seam(|| {
            let token = CancelToken::new();
            token.request_cleanup(request(TmuxCleanupIntent::PidOnly));
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 0);
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 0);
        });
    }

    #[test]
    fn pid_only_without_identity_preserves_fail_open_dispatch() {
        with_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid_without_identity_for_test(42);

            let outcome = token.request_cleanup(request(TmuxCleanupIntent::PidOnly));

            assert!(outcome.pid_killed);
            assert!(!outcome.retry_pid_cleanup);
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 1);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 1);
        });
    }



    #[test]
    fn failed_pid_dispatch_rolls_back_claim_for_retry() {
        with_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());
            PID_KILL_SUCCEEDS.store(false, Ordering::Relaxed);

            token.request_cleanup(request(TmuxCleanupIntent::PidOnly));
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 1);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 0);

            PID_KILL_SUCCEEDS.store(true, Ordering::Relaxed);
            token.request_cleanup(request(TmuxCleanupIntent::PidOnly));
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 2);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 1);
        });
    }




    #[test]
    fn preserve_does_not_clear_or_consume_cleanup_targets() {
        with_seam(|| {
            let process = CancelToken::new();
            process.store_child_pid(std::process::id());
            let preserve = process.request_cleanup(request(TmuxCleanupIntent::PreserveSession));
            assert!(!preserve.pid_killed && !preserve.tmux_killed);
            assert_eq!(process.pid_kill_claim.load(Ordering::Acquire), 0);
            assert!(process.child_pid.lock().unwrap().is_some());
            let end = process.request_cleanup(request(TmuxCleanupIntent::CleanupSession));
            assert!(end.pid_killed);
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 1);

            let named = CancelToken::new();
            bind(&named, "AgentDesk-claude-executor-preserve");
            named.store_child_pid(std::process::id());
            let preserve = named.request_cleanup(request(TmuxCleanupIntent::PreserveSession));
            assert!(!preserve.pid_killed && !preserve.tmux_killed);
            assert!(named.tmux_binding.lock().unwrap().is_some());
            let refusal = named.request_cleanup(request(TmuxCleanupIntent::CleanupSession));
            assert!(refusal.host_refused);
            assert_eq!(named.pid_kill_claim.load(Ordering::Acquire), 0);
            assert!(named.child_pid.lock().unwrap().is_some());
            assert!(named.tmux_binding.lock().unwrap().is_some());
            assert_eq!(tmux_kill_dispatches_for_test(), 0);
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn stale_binding_is_retained_and_dispatches_no_primitive() {
        with_seam(|| {
            let token = CancelToken::new();
            let name = "AgentDesk-claude-executor-stale";
            bind(&token, name);
            token.store_child_pid(std::process::id());
            authority::publish(
                ProviderKind::Claude,
                name,
                token.claude_interrupt_generation + 1,
            );

            let outcome = token.request_cleanup(request(TmuxCleanupIntent::CleanupSession));

            assert_eq!(outcome.authorization, KillAuthorizationState::Stale);
            assert_eq!(PID_KILL_DISPATCHES.load(Ordering::Relaxed), 0);
            assert_eq!(tmux_kill_dispatches_for_test(), 0);
            assert!(token.tmux_binding.lock().unwrap().is_some());
            assert!(token.child_pid.lock().unwrap().is_some());
        });
    }
}
