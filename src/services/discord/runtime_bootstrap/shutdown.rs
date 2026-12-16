use super::*;
use crate::services::tui_o::ownership::GatewayTransition;

/// On SIGTERM, persist queue/inflight/last_message state before consuming the shutdown slot.
/// Spawned once per slot-holding runtime; tmux/TUI sessions survive.
pub(super) fn run_bot_spawn_sigterm_handler(
    shared: &Arc<SharedData>,
    provider_for_shutdown: ProviderKind,
) -> tokio::task::JoinHandle<()> {
    let shared_for_signal = shared.clone();
    let source = SigtermSource::take();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let Some(boundaries) = source.wait().await else {
                return;
            };
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] 🛑 SIGTERM received — graceful shutdown");

            shared_for_signal.restart.legacy_sigterm();

            let (after_initial, before_final) = boundaries;
            persist_sigterm_state_with_boundaries(
                &shared_for_signal,
                &provider_for_shutdown,
                after_initial,
                before_final,
            )
            .await;

            // Drain before releasing the slot: a peer may consume the last slot.
            let exit_status =
                match crate::services::stream_json_cli::child_ownership::shutdown().await {
                    Ok(()) => 0,
                    Err(error) => {
                        tracing::error!(%error, "SIGTERM agy shutdown did not settle");
                        1
                    }
                };

            // Wait for all providers to finish saving before exiting.
            // CAS guard: skip if this provider already decremented via deferred restart path.
            if shared_for_signal
                .restart
                .shutdown_counted
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
            {
                if shared_for_signal
                    .restart
                    .shutdown_remaining
                    .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
                    == 1
                {
                    std::process::exit(exit_status);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = (source, shared_for_signal, provider_for_shutdown);
    })
}

#[cfg(unix)]
type Boundary = Box<dyn FnOnce() + Send>;

/// Where the handler's signal comes from; a test source never installs the process-wide handler.
enum SigtermSource {
    /// Registered when the handler is spawned, so it is armed once spawning returns.
    #[cfg(unix)]
    Os(Option<tokio::signal::unix::Signal>),
    #[cfg(not(unix))]
    Os,
    #[cfg(all(test, unix))]
    Test(SigtermForTest),
}

#[cfg(all(test, unix))]
pub(super) struct SigtermForTest {
    pub(super) signal: tokio::sync::oneshot::Receiver<()>,
    pub(super) after_initial: Boundary,
    pub(super) before_final: Boundary,
}

impl SigtermSource {
    fn take() -> Self {
        #[cfg(all(test, unix))]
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

    /// Resolves with the persistence boundaries once the signal arrives; `None` means never.
    #[cfg(unix)]
    async fn wait(self) -> Option<(Boundary, Boundary)> {
        let none = || -> (Boundary, Boundary) { (Box::new(|| {}), Box::new(|| {})) };
        match self {
            // A peer handler may have taken the signal while this runtime was still booting.
            Self::Os(sigterm) => {
                let mut sigterm = sigterm?;
                let mut mark = super::boot_sigterm::watch();
                tokio::select! {
                    received = sigterm.recv() => {
                        received?;
                        super::boot_sigterm::mark();
                    }
                    () = super::boot_sigterm::signalled(&mut mark) => {}
                }
                Some(none())
            }
            #[cfg(all(test, unix))]
            Self::Test(test) => {
                test.signal.await.ok()?;
                Some((test.after_initial, test.before_final))
            }
        }
    }
}

#[cfg(all(test, unix))]
thread_local! {
    pub(super) static SIGTERM_FOR_TEST: std::cell::RefCell<Option<SigtermForTest>> = const { std::cell::RefCell::new(None) };
}

/// Persist both restart snapshots around inflight marking without exiting the process.
async fn persist_sigterm_state_with_boundaries(
    shared: &SharedData,
    provider: &ProviderKind,
    after_initial: impl FnOnce(),
    before_final: impl FnOnce(),
) -> [crate::services::turn_orchestrator::RestartDrainAllResult; 2] {
    // Save queues and catch-up checkpoints before network I/O can block shutdown.

    let initial_drain = mailbox_restart_drain_all(shared, provider).await;
    let queue_count = initial_drain.queued_count;
    if !initial_drain.persistence_errors.is_empty() {
        tracing::error!(
            failures = initial_drain.persistence_errors.len(),
            "SIGTERM initial drain observed pending-queue persistence failure(s)"
        );
    }
    if queue_count > 0 {
        let ts3 = chrono::Local::now().format("%H:%M:%S");
        tracing::info!("  [{ts3}] 📋 mailbox persisted {queue_count} pending queue item(s)");
    }

    // Persist last_message_ids for catch-up polling after restart
    {
        let ids: std::collections::HashMap<u64, u64> = shared
            .last_message_ids
            .iter()
            .map(|entry| (entry.key().get(), *entry.value()))
            .collect();
        if !ids.is_empty() {
            runtime_store::save_all_last_message_ids(provider.as_str(), &ids);
        }
    }

    after_initial();

    // Preserve inflight state for silent re-attach. A failed or partial pass is reported and the
    // final drain still runs: an unmarked row is lost to the next boot either way.
    let ts2 = chrono::Local::now().format("%H:%M:%S");
    let report = inflight::mark_restart_mode_blocking(
        provider.clone(),
        crate::domain::lifecycle::InflightRestartMode::DrainRestart,
    )
    .await;
    if report.marked > 0 {
        tracing::info!(
            "  [{ts2}] 🔖 marked {} inflight turn(s) as drain_restart",
            report.marked
        );
    }
    if !report.failed.is_empty() || report.incomplete {
        tracing::error!(
            provider = provider.as_str(),
            failed = ?report.failed,
            incomplete = report.incomplete,
            "SIGTERM inflight restart marking left rows unmarked"
        );
    }

    before_final();

    // Re-save queues and checkpoints to capture turns finishing during the initial pass.
    let final_drain_block = {
        let final_drain = mailbox_restart_drain_all(shared, provider).await;
        let queue_count = final_drain.queued_count;
        if !final_drain.persistence_errors.is_empty() {
            tracing::error!(
                failures = final_drain.persistence_errors.len(),
                "SIGTERM final drain observed pending-queue persistence failure(s)"
            );
        }
        if queue_count > 0 {
            let ts4 = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts4}] 📋 mailbox final drain: {queue_count} pending queue item(s)");
        }
        final_drain
    };
    {
        let ids: std::collections::HashMap<u64, u64> = shared
            .last_message_ids
            .iter()
            .map(|entry| (entry.key().get(), *entry.value()))
            .collect();
        if !ids.is_empty() {
            runtime_store::save_all_last_message_ids(provider.as_str(), &ids);
        }
    }
    [initial_drain, final_drain_block]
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
    // The backend is gone: close O admission, even against a late re-acquisition, before the
    // lease task is aborted and drops the lease.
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

/// Run the gateway backend and clear its waiter intent before diagnostics or
/// lease release so peers stop handing back to a stopped backend.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_run_gateway_backend(
    mut client: serenity::Client,
    provider_for_error: &ProviderKind,
    gateway_waiter: Option<GatewayWaiterGuard>,
    gateway_lease_task: Option<GatewayLeaseTask>,
    startup_reconcile_remaining_for_client_start: Arc<std::sync::atomic::AtomicUsize>,
    startup_doctor_started_for_client_start: Arc<std::sync::atomic::AtomicBool>,
    health_registry_for_client_start: Arc<health::HealthRegistry>,
    api_port: u16,
) {
    let gateway_backend_task = tokio::spawn(async move { client.start().await });
    finish_gateway_backend(
        gateway_backend_task,
        provider_for_error,
        gateway_waiter,
        gateway_lease_task,
        run_startup_diagnostic_after_reconcile_barrier(
            startup_reconcile_remaining_for_client_start,
            startup_doctor_started_for_client_start,
            health_registry_for_client_start,
            api_port,
        ),
    )
    .await;
}

#[cfg(test)]
#[path = "shutdown_sigterm_tests.rs"]
mod sigterm_tests;

#[cfg(test)]
#[path = "home_lifecycle_tests.rs"]
pub(super) mod home_lifecycle_tests;

#[cfg(test)]
mod gateway_waiter_tests {
    use super::*;
    use crate::services::cluster::intake_worker_capabilities::capabilities_with_runtime_state;
    use crate::services::cluster::node_registry::node_awaits_gateway;

    fn advertised(provider: &str) -> bool {
        node_awaits_gateway(
            &serde_json::json!({
                "capabilities": capabilities_with_runtime_state(&serde_json::json!({}))
            }),
            provider,
        )
    }

    #[tokio::test]
    async fn gateway_waiter_exit_arms_withdraw_before_diagnostic_and_lease_abort() {
        for exit in 0..4 {
            let provider = format!("gateway-waiter-exit-{exit}");
            let waiter = GatewayWaiterGuard::new(&provider);
            let backend = tokio::spawn(async move {
                match exit {
                    0 => Ok(()),
                    1 => Err("backend error"),
                    2 => panic!("backend panic"),
                    _ => std::future::pending::<Result<(), &str>>().await,
                }
            });
            if exit == 3 {
                backend.abort();
            }
            let lease = tokio::spawn(std::future::pending());
            let lease_watch = lease.abort_handle();
            let mut diagnosed = false;
            assert!(advertised(&provider));
            finish_gateway_backend(
                backend,
                &ProviderKind::Codex,
                Some(waiter),
                Some(gateway_task(
                    crate::services::tui_o::ownership::gate(&provider),
                    lease,
                )),
                async {
                    assert!(
                        !advertised(&provider),
                        "waiter survived backend exit {exit}"
                    );
                    assert!(
                        !lease_watch.is_finished(),
                        "lease released before diagnostic"
                    );
                    diagnosed = true;
                },
            )
            .await;
            assert!(diagnosed);
            assert!(lease_watch.is_finished());
            assert!(!advertised(&provider));
        }
    }

    /// Records the ownership its lease task saw when the abort dropped it.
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

    /// Guards that a re-acquisition landing while backend-exit diagnostics run keeps O closed.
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

    #[tokio::test]
    async fn gateway_waiter_cancel_and_prebackend_panic_withdraw_intent() {
        for panic_before_backend in [false, true] {
            let provider = format!("gateway-waiter-unwind-{panic_before_backend}");
            let task_provider = provider.clone();
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                let _waiter = GatewayWaiterGuard::new(&task_provider);
                started_tx.send(()).unwrap();
                release_rx.await.unwrap();
                if panic_before_backend {
                    panic!("failure before backend creation");
                }
                std::future::pending::<()>().await;
            });
            started_rx.await.unwrap();
            assert!(advertised(&provider));
            if panic_before_backend {
                release_tx.send(()).unwrap();
            } else {
                task.abort();
            }
            let error = task.await.unwrap_err();
            assert_eq!(error.is_panic(), panic_before_backend);
            assert_eq!(error.is_cancelled(), !panic_before_backend);
            assert!(!advertised(&provider));
        }
    }

    #[tokio::test]
    async fn gateway_waiter_last_same_provider_owner_controls_advertisement() {
        for cancel_first in [false, true] {
            let provider = format!("gateway-waiter-count-{cancel_first}");
            let first = GatewayWaiterGuard::new(&format!(" {} ", provider.to_uppercase()));
            let survivor = GatewayWaiterGuard::new(&provider);
            if cancel_first {
                let task = tokio::spawn(async move {
                    let _first = first;
                    std::future::pending::<()>().await;
                });
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            } else {
                drop(first);
            }
            assert!(
                advertised(&provider),
                "surviving bot lost its waiter advertisement"
            );
            drop(survivor);
            assert!(!advertised(&provider));
        }
    }
}
