use super::*;
use crate::services::chat::mailbox_ops::mailbox_restart_drain_all;
use crate::services::tui_o::ownership::GatewayTransition;

pub(super) fn run_bot_spawn_sigterm_handler(
    shared: &Arc<SharedData>,
    provider_for_shutdown: ProviderKind,
) -> tokio::task::JoinHandle<()> {
    let shared_for_signal = shared.clone();
    let source = SigtermSource::take();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let Some(before_final) = source.wait().await else {
                return;
            };
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] 🛑 SIGTERM received — graceful shutdown");

            shared_for_signal.restart.legacy_sigterm();

            persist_sigterm_state(&shared_for_signal, &provider_for_shutdown, before_final).await;

            crate::services::chat::recovery::boot::sigterm::release_boot_slot(
                &shared_for_signal,
                || true,
            );
        }
        #[cfg(not(unix))]
        let _ = (source, shared_for_signal, provider_for_shutdown);
    })
}

#[cfg(unix)]
type Boundary = Box<dyn FnOnce() + Send>;

enum SigtermSource {
    #[cfg(unix)]
    Os(Option<tokio::signal::unix::Signal>),
    #[cfg(not(unix))]
    Os,
    #[cfg(all(any(test, feature = "test-support"), unix))]
    Test(SigtermForTest),
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(super) struct SigtermForTest {
    pub(super) signal: tokio::sync::oneshot::Receiver<()>,
    pub(super) before_final: Boundary,
}

impl SigtermSource {
    fn take() -> Self {
        #[cfg(all(any(test, feature = "test-support"), unix))]
        if let Some(test) = SIGTERM_FOR_TEST.with(|slot| slot.borrow_mut().take()) {
            return Self::Test(test);
        }
        Self::os()
    }

    #[cfg(unix)]
    fn os() -> Self {
        Self::Os(tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok())
    }

    #[cfg(not(unix))]
    fn os() -> Self {
        Self::Os
    }

    #[cfg(unix)]
    async fn wait(self) -> Option<Boundary> {
        match self {
            Self::Os(sigterm) => {
                let mut sigterm = sigterm?;
                let mut mark = crate::services::chat::recovery::boot::sigterm::watch();
                tokio::select! {
                    received = sigterm.recv() => {
                        received?;
                        crate::services::chat::recovery::boot::sigterm::mark();
                    }
                    () = crate::services::chat::recovery::boot::sigterm::signalled(&mut mark) => {}
                }
                Some(Box::new(|| {}))
            }
            #[cfg(all(any(test, feature = "test-support"), unix))]
            Self::Test(test) => {
                test.signal.await.ok()?;
                Some(test.before_final)
            }
        }
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
thread_local! {
    pub(super) static SIGTERM_FOR_TEST: std::cell::RefCell<Option<SigtermForTest>> = const { std::cell::RefCell::new(None) };
}

pub(super) async fn drain_and_save(
    shared: &SharedData,
    provider: &ProviderKind,
    phase: &str,
) -> crate::services::turn_orchestrator::RestartDrainAllResult {
    let drain = mailbox_restart_drain_all(shared, provider).await;
    let queue_count = drain.queued_count;
    if !drain.persistence_errors.is_empty() {
        tracing::error!(
            failures = drain.persistence_errors.len(),
            "{phase} observed pending-queue persistence failure(s)"
        );
    }
    if queue_count > 0 {
        tracing::info!(phase, queue_count, "mailbox persisted pending queue items");
    }
    bot_runtime::persist_last_message_checkpoints(shared, provider);
    drain
}

async fn persist_sigterm_state(
    shared: &SharedData,
    provider: &ProviderKind,
    before_final: impl FnOnce(),
) -> [crate::services::turn_orchestrator::RestartDrainAllResult; 2] {
    let initial = drain_and_save(shared, provider, "SIGTERM initial drain").await;
    before_final();
    let final_drain = drain_and_save(shared, provider, "SIGTERM final drain").await;
    [initial, final_drain]
}

async fn finish_gateway_backend<E, F>(
    gateway_backend_task: tokio::task::JoinHandle<Result<(), E>>,
    provider_for_error: &ProviderKind,
    gateway_waiter: Option<GatewayWaiterGuard>,
    gateway_lease_task: Option<GatewayLeaseTask>,
    diagnostic: F,
) where
    E: std::fmt::Display,
    F: std::future::Future<Output = ()>,
{
    match gateway_backend_task.await {
        Ok(Ok(())) => {
            tracing::warn!(
                "  ✗ {} gateway backend exited without error",
                provider_for_error.display_name()
            );
        }
        Ok(Err(error)) => {
            tracing::warn!(
                "  ✗ {} bot error: {error}",
                provider_for_error.display_name()
            );
        }
        Err(join_error) if join_error.is_panic() => {
            tracing::error!(
                "  ✗ {} gateway backend task panicked: {join_error}",
                provider_for_error.display_name()
            );
        }
        Err(join_error) => {
            tracing::warn!(
                "  ✗ {} gateway backend task ended unexpectedly: {join_error}",
                provider_for_error.display_name()
            );
        }
    }
    if let Some(task) = &gateway_lease_task {
        let _ = task.gate.apply_gateway(GatewayTransition::Close(task.run));
    }
    drop(gateway_waiter);
    diagnostic.await;
    if let Some(task) = gateway_lease_task {
        task.join.abort();
        let _ = task.join.await;
    }
}

pub(super) async fn run_bot_run_gateway_backend(
    mut client: serenity::Client,
    provider_for_error: &ProviderKind,
    gateway_waiter: Option<GatewayWaiterGuard>,
    gateway_lease_task: Option<GatewayLeaseTask>,
    reconcile: Arc<ReconcileBarrier>,
) {
    let gateway_backend_task = tokio::spawn(async move { client.start().await });
    finish_gateway_backend(
        gateway_backend_task,
        provider_for_error,
        gateway_waiter,
        gateway_lease_task,
        reconcile.arrive(None),
    )
    .await;
}

#[cfg(any(test, feature = "test-support"))]
#[path = "shutdown_sigterm_tests.rs"]
mod sigterm_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "home_lifecycle_tests.rs"]
pub(super) mod home_lifecycle_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "shutdown/gateway_waiter_tests"]
mod gateway_waiter_tests {
    use super::*;

    fn gateway_task(
        gate: Arc<crate::services::tui_o::ownership::OwnershipGate>,
        join: tokio::task::JoinHandle<()>,
    ) -> GatewayLeaseTask {
        let run = 1;
        assert!(
            gate.apply_gateway(GatewayTransition::Grant(None, run, None))
                .is_ok()
        );
        GatewayLeaseTask { gate, join, run }
    }

    struct LeaseDropProbe {
        gate: Arc<crate::services::tui_o::ownership::OwnershipGate>,
        seen: Arc<std::sync::Mutex<Option<GatewayOwnership>>>,
    }

    impl Drop for LeaseDropProbe {
        fn drop(&mut self) {
            *self.seen.lock().unwrap() = Some(self.gate.current());
        }
    }

    use crate::services::tui_o::ownership::GatewayOwnership;

    #[tokio::test]
    async fn backend_exit_closes_o_admission_before_the_lease_task_drops_the_lease() {
        let gate = Arc::new(crate::services::tui_o::ownership::OwnershipGate::default());
        let seen = Arc::new(std::sync::Mutex::new(None));
        let probe = LeaseDropProbe {
            gate: gate.clone(),
            seen: seen.clone(),
        };
        let lease = tokio::spawn(async move {
            let _probe = probe;
            std::future::pending::<()>().await;
        });
        let backend = tokio::spawn(async { Ok::<(), &str>(()) });
        finish_gateway_backend(
            backend,
            &ProviderKind::Codex,
            None,
            Some(gateway_task(gate.clone(), lease)),
            async {
                assert_eq!(
                    gate.admit(|epoch| epoch),
                    None,
                    "admission open after backend exit"
                );
            },
        )
        .await;
        assert_eq!(*seen.lock().unwrap(), Some(GatewayOwnership::Lost));
    }

    #[tokio::test]
    async fn a_lease_reacquired_during_the_exit_diagnostic_keeps_o_admission_closed() {
        let provider = ProviderKind::Unsupported("o-late-reacquire".into());
        let gate = crate::services::tui_o::ownership::gate(provider.as_str());
        let lease = gateway_task(gate.clone(), tokio::spawn(std::future::pending::<()>()));
        let run = lease.run;
        assert!(gate.apply_gateway(GatewayTransition::Suspend(run)).is_ok());
        let backend = tokio::spawn(async { Ok::<(), &str>(()) });
        finish_gateway_backend(backend, &provider, None, Some(lease), async {
            assert_eq!(
                gate.apply_gateway(GatewayTransition::Grant(Some(run), run + 1, None)),
                Err(crate::services::tui_o::ownership::GatewayTransitionError::Retired)
            );
        })
        .await;
        assert_eq!(gate.admit(|epoch| epoch), None);
    }
}
