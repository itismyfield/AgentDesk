use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use super::worker_registry::WorkerSpec;

pub(super) const WORKER_LOCAL_SHUTDOWN_GRACE: Duration = Duration::from_secs(30);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_secs(1);

const RECOVERY_OBSERVATION_TTL: Duration = Duration::from_secs(600);

static WORKER_RECOVERY_STATES: LazyLock<Mutex<HashMap<&'static str, WorkerRecoveryState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkerLocalTerminalReason {
    Returned,
    Panicked,
    Cancelled,
}

impl WorkerLocalTerminalReason {
    pub(super) const fn as_doc_str(self) -> &'static str {
        match self {
            Self::Returned => "returned",
            Self::Panicked => "panicked",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
struct WorkerRecoveryState {
    last_reason: &'static str,
    observed_at: Instant,
}

impl WorkerRecoveryState {
    fn is_expired(&self, now: Instant) -> bool {
        now.duration_since(self.observed_at) >= RECOVERY_OBSERVATION_TTL
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerRunOutcome {
    Unexpected(WorkerLocalTerminalReason),
    Shutdown(WorkerLocalTerminalReason),
}

pub(super) async fn supervise_worker_local<MakeFuture, Fut, RecordTerminal>(
    spec: WorkerSpec,
    shutdown: Arc<AtomicBool>,
    make_future: MakeFuture,
    record_terminal: RecordTerminal,
) where
    MakeFuture: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
    RecordTerminal: FnOnce(WorkerLocalTerminalReason, bool) + Send + 'static,
{
    match run_worker_once(spec, shutdown, make_future()).await {
        WorkerRunOutcome::Unexpected(reason) => {
            record_recovery_state(spec.name, reason);
            record_terminal(reason, false);
        }
        WorkerRunOutcome::Shutdown(reason) => record_terminal(reason, true),
    }
}

async fn run_worker_once<F>(
    spec: WorkerSpec,
    shutdown: Arc<AtomicBool>,
    future: F,
) -> WorkerRunOutcome
where
    F: Future<Output = ()> + Send + 'static,
{
    let mut worker_handle = tokio::spawn(future);
    tokio::select! {
        result = &mut worker_handle => classify_join_result(result),
        _ = wait_until_shutdown(shutdown) => {
            tracing::info!(
                worker = spec.name,
                restart = spec.restart_policy.as_doc_str(),
                "worker-local Tokio supervisor waiting for worker shutdown cleanup"
            );
            let grace = tokio::time::sleep(WORKER_LOCAL_SHUTDOWN_GRACE);
            tokio::pin!(grace);
            let outcome = tokio::select! {
                result = &mut worker_handle => classify_join_result(result),
                _ = &mut grace => {
                    tracing::warn!(
                        worker = spec.name,
                        restart = spec.restart_policy.as_doc_str(),
                        "worker-local Tokio worker exceeded graceful shutdown timeout; aborting"
                    );
                    worker_handle.abort();
                    classify_join_result(worker_handle.await)
                }
            };
            let WorkerRunOutcome::Unexpected(reason) = outcome else {
                unreachable!("classify_join_result always returns an unexpected terminal reason")
            };
            WorkerRunOutcome::Shutdown(reason)
        }
    }
}

fn classify_join_result(result: Result<(), tokio::task::JoinError>) -> WorkerRunOutcome {
    match result {
        Ok(()) => WorkerRunOutcome::Unexpected(WorkerLocalTerminalReason::Returned),
        Err(error) if error.is_panic() => {
            WorkerRunOutcome::Unexpected(WorkerLocalTerminalReason::Panicked)
        }
        Err(error) if error.is_cancelled() => {
            WorkerRunOutcome::Unexpected(WorkerLocalTerminalReason::Cancelled)
        }
        Err(error) => {
            tracing::warn!(join_error = %error, "worker-local Tokio worker join failed");
            WorkerRunOutcome::Unexpected(WorkerLocalTerminalReason::Cancelled)
        }
    }
}

async fn wait_until_shutdown(shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Acquire) {
        tokio::time::sleep(SHUTDOWN_POLL_INTERVAL).await;
    }
}

fn record_recovery_state(worker: &'static str, reason: WorkerLocalTerminalReason) {
    WORKER_RECOVERY_STATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(
            worker,
            WorkerRecoveryState {
                last_reason: reason.as_doc_str(),
                observed_at: Instant::now(),
            },
        );
}

fn recovery_snapshot() -> Vec<(&'static str, WorkerRecoveryState)> {
    let now = Instant::now();
    let mut states = WORKER_RECOVERY_STATES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    states.retain(|_, state| !state.is_expired(now));
    states
        .iter()
        .map(|(worker, state)| (*worker, state.clone()))
        .collect()
}

pub(crate) fn recovery_health_reasons() -> Vec<String> {
    recovery_snapshot()
        .into_iter()
        .map(|(worker, _)| format!("worker_local_loop_owned_terminated:{worker}"))
        .collect()
}

pub(crate) fn recovery_runtime_json() -> serde_json::Value {
    let workers: Vec<serde_json::Value> = recovery_snapshot()
        .into_iter()
        .map(|(worker, state)| {
            serde_json::json!({
                "worker": worker,
                "classification": "loop_owned_terminated",
                "last_reason": state.last_reason,
            })
        })
        .collect();
    serde_json::json!({ "workers": workers })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::worker_registry::{WORKER_SPECS, WorkerExecutionScope, WorkerRestartPolicy};
    use std::sync::atomic::AtomicUsize;

    fn loop_owned_spec() -> WorkerSpec {
        WORKER_SPECS
            .iter()
            .copied()
            .find(|spec| {
                spec.execution_scope == WorkerExecutionScope::WorkerLocal
                    && spec.restart_policy == WorkerRestartPolicy::LoopOwned
            })
            .expect("loop-owned worker-local spec")
    }

    fn clear_recovery_state(worker: &str) {
        WORKER_RECOVERY_STATES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(worker);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_for_inner_cleanup() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let cleanup_ran = Arc::new(AtomicBool::new(false));
        let worker_shutdown = shutdown.clone();
        let worker_cleanup = cleanup_ran.clone();
        let expected_terminal = Arc::new(AtomicBool::new(false));
        let observed_expected = expected_terminal.clone();
        let supervisor = tokio::spawn(supervise_worker_local(
            loop_owned_spec(),
            shutdown.clone(),
            move || {
                let worker_shutdown = worker_shutdown.clone();
                let worker_cleanup = worker_cleanup.clone();
                async move {
                    wait_until_shutdown(worker_shutdown).await;
                    worker_cleanup.store(true, Ordering::Release);
                }
            },
            move |_, expected_shutdown| {
                observed_expected.store(expected_shutdown, Ordering::Release);
            },
        ));
        tokio::task::yield_now().await;
        shutdown.store(true, Ordering::Release);
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        supervisor.await.expect("supervisor exits after cleanup");
        assert!(cleanup_ran.load(Ordering::Acquire));
        assert!(expected_terminal.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn loop_owned_worker_remains_non_restartable() {
        let mut spec = loop_owned_spec();
        spec.name = "test_loop_owned_single_run_worker";
        let spawns = Arc::new(AtomicUsize::new(0));
        let terminal = Arc::new(AtomicUsize::new(0));
        let factory_spawns = spawns.clone();
        let observed_terminal = terminal.clone();
        supervise_worker_local(
            spec,
            Arc::new(AtomicBool::new(false)),
            move || {
                let spawns = factory_spawns.clone();
                async move {
                    spawns.fetch_add(1, Ordering::AcqRel);
                }
            },
            move |_, expected_shutdown| {
                assert!(!expected_shutdown);
                observed_terminal.fetch_add(1, Ordering::AcqRel);
            },
        )
        .await;
        clear_recovery_state(spec.name);
        assert_eq!(spawns.load(Ordering::Acquire), 1);
        assert_eq!(terminal.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn loop_owned_unexpected_exit_exposes_terminated_reason() {
        let mut spec = loop_owned_spec();
        spec.name = "test_loop_owned_terminated_worker";
        supervise_worker_local(
            spec,
            Arc::new(AtomicBool::new(false)),
            move || async move {},
            |_, _| {},
        )
        .await;
        assert!(
            recovery_health_reasons()
                .contains(&format!("worker_local_loop_owned_terminated:{}", spec.name))
        );
        clear_recovery_state(spec.name);
    }
}
