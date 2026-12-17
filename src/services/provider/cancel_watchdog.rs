use super::CancelToken;
use super::cancel_token_cleanup::executor::{CleanupRequest, TmuxCleanupIntent};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

impl crate::services::process::reaping::ReapingChild {
    pub fn track_cancel_token(&mut self, token: Option<&Arc<CancelToken>>) {
        self.track_reap(token.map(|token| {
            let generation = token.child_reap_generation();
            let token = Arc::downgrade(token);
            move |child: &mut std::process::Child| match token.upgrade() {
                Some(token) => token.try_reap_child(child, generation),
                None => child.try_wait(),
            }
        }));
    }
}

/// Poll one cancellation boundary. The token remains the sole owner of its target.
pub(crate) fn poll_cancel_watchdog(token: &CancelToken, label: &'static str) -> bool {
    if token.is_completion_cleanup() {
        tracing::debug!(
            provider_cancel_watchdog = label,
            cancel_source = ?token.cancel_source(),
            cancel_source_kind = ?token.cancel_source_kind(),
            "cancel watchdog exiting after normal completion cleanup"
        );
        return true;
    }
    if !token.cancelled.load(Ordering::Acquire) {
        return false;
    }

    let cleanup_outcome = token.request_cleanup(CleanupRequest {
        cancel_source: "provider_cancel_dispatch".to_string(),
        intent: TmuxCleanupIntent::PidOnly,
        termination_reason: None,
        hard_stop_target: None,
    });
    tracing::warn!(
        provider_cancel_watchdog = label,
        cancel_source = ?token.cancel_source(),
        cancel_source_kind = ?token.cancel_source_kind(),
        ?cleanup_outcome,
        "cancel watchdog dispatched token-owned cleanup"
    );
    !cleanup_outcome.retry_pid_cleanup
}

pub struct CancelWatchdog {
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl CancelWatchdog {
    fn new(done: Arc<AtomicBool>, handle: JoinHandle<()>) -> Self {
        Self {
            done,
            handle: Some(handle),
        }
    }
}

impl Drop for CancelWatchdog {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

pub fn spawn_cancel_watchdog(
    token: Option<Arc<CancelToken>>,
    label: &'static str,
) -> Option<CancelWatchdog> {
    let token = token?;
    let done = Arc::new(AtomicBool::new(false));
    let done_for_thread = Arc::clone(&done);
    let work = move || {
        while !done_for_thread.load(Ordering::Relaxed) {
            if poll_cancel_watchdog(&token, label) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    Some(CancelWatchdog::new(done, spawn_worker(work)))
}

fn spawn_worker<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    #[cfg(any(test, feature = "test-support"))]
    let work = {
        use super::cancel_token_cleanup::executor::{
            real_pid_kill_enabled_for_test, with_real_pid_kill,
        };
        let real_pid_kill = real_pid_kill_enabled_for_test();
        move || {
            if real_pid_kill {
                with_real_pid_kill(work)
            } else {
                work()
            }
        }
    };
    std::thread::spawn(work)
}

#[cfg(test)]
mod tests {
    #[test]
    fn watchdog_inherits_only_the_scoped_pid_opt_in_and_restores_it_on_unwind() {
        use crate::services::provider::cancel_token_cleanup::executor::{
            real_pid_kill_enabled_for_test as enabled, with_real_pid_kill,
        };
        use crate::test_support::wait::{WAIT_CAP, join_within};
        assert!(!enabled());
        assert!(!join_within(spawn_worker(enabled), WAIT_CAP));
        let child = with_real_pid_kill(|| {
            assert!(enabled());
            with_real_pid_kill(|| assert!(enabled()));
            assert!(enabled());
            let unwind = std::panic::catch_unwind(|| with_real_pid_kill(|| panic!("restore")));
            assert!(unwind.is_err());
            assert!(enabled());
            assert!(!join_within(std::thread::spawn(enabled), WAIT_CAP));
            spawn_worker(enabled)
        });
        assert!(!enabled());
        assert!(join_within(child, WAIT_CAP));
        assert!(!join_within(spawn_worker(enabled), WAIT_CAP));
    }

    #[test]
    fn live_token_never_dispatches_cleanup_without_cancel() {
        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());
            for _ in 0..24 {
                assert!(!poll_cancel_watchdog(&token, "long-active-turn"));
            }
            assert_eq!(pid_kill_dispatches_for_test(), 0);
            assert!(!crate::services::provider::cancel_requested(Some(&token)));
            assert_eq!(token.cancel_source(), None);
        });
    }

    use super::*;
    use crate::services::provider::CancelSource;
    use crate::services::provider::cancel_token_cleanup::executor::{
        pid_kill_dispatches_for_test, with_executor_dispatch_seam,
    };

    #[test]
    fn explicit_cancel_dispatches_token_current_pid_without_raw_pid_argument() {
        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());

            token.publish_cancel("manual_cancel");
            assert!(poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(pid_kill_dispatches_for_test(), 1);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 1);
            assert_eq!(token.cancel_source().as_deref(), Some("manual_cancel"));
            assert_eq!(token.cancel_source_kind(), Some(CancelSource::Other));
        });
    }

    #[test]
    fn completion_cleanup_skips_cancel_attribution_and_dispatch() {
        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(4712);
            token.mark_completion_cleanup();

            assert!(poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(pid_kill_dispatches_for_test(), 0);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 0);
            assert_eq!(token.cancel_source_kind(), None);
            assert!(!token.cancelled.load(Ordering::Acquire));
        });
    }

    #[test]
    fn external_cancel_without_source_uses_dispatch_label() {
        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());
            token.cancelled.store(true, Ordering::Relaxed);

            assert!(poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(pid_kill_dispatches_for_test(), 1);
            assert_eq!(
                token.cancel_source().as_deref(),
                Some("provider_cancel_dispatch")
            );
            assert_eq!(token.cancel_source_kind(), Some(CancelSource::Other));
        });
    }

    #[test]
    fn delayed_watchdog_preserves_existing_external_cancel_source() {
        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());
            token.publish_cancel("explicit_stop");

            assert!(poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(pid_kill_dispatches_for_test(), 1);
            assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
            assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
        });
    }

    #[test]
    fn failed_pid_cleanup_keeps_watchdog_alive_for_retry() {
        use crate::services::provider::cancel_token_cleanup::executor::set_pid_kill_succeeds_for_test;

        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());
            token.cancelled.store(true, Ordering::Relaxed);
            set_pid_kill_succeeds_for_test(false);

            assert!(!poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(pid_kill_dispatches_for_test(), 1);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 0);

            set_pid_kill_succeeds_for_test(true);
            assert!(poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(pid_kill_dispatches_for_test(), 2);
            assert_eq!(token.pid_kill_claim.load(Ordering::Acquire), 1);
        });
    }

    #[test]
    fn cleanup_does_not_replace_existing_specific_cancel_source() {
        with_executor_dispatch_seam(|| {
            let token = CancelToken::new();
            token.store_child_pid(std::process::id());
            token.set_cancel_source("explicit_stop");
            token.cancelled.store(true, Ordering::Relaxed);

            assert!(poll_cancel_watchdog(&token, "test-watchdog"));
            assert_eq!(token.cancel_source().as_deref(), Some("explicit_stop"));
            assert_eq!(token.cancel_source_kind(), Some(CancelSource::ExplicitStop));
        });
    }
}
