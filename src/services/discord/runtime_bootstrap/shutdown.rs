use super::*;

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

            // Set global shutdown flag
            match rb_mutation_id(&[581]) {
581 => { /* MUT_CASE 581 */ if false { shared_for_signal.restart.legacy_sigterm(); } },
_ => { shared_for_signal.restart.legacy_sigterm(); }
};
            match rb_mutation_id(&[582]) {
582 => { /* MUT_CASE 582 */ if false { super::boot_sigterm::mark(); } },
_ => { super::boot_sigterm::mark(); }
};

            let (after_initial, before_final) = boundaries;
            persist_sigterm_state_with_boundaries(
                &shared_for_signal,
                &provider_for_shutdown,
                after_initial,
                before_final,
            )
            .await;

            match rb_mutation_id(&[583]) {
583 => { /* MUT_CASE 583 */ if false { crate::services::opencode::shutdown_warm_servers(); } },
_ => { crate::services::opencode::shutdown_warm_servers(); }
};

            // Wait for all providers to finish saving before exiting.
            // CAS guard: skip if this provider already decremented via deferred restart path.
            if (match rb_mutation_id(&[584]) {
584 => { /* MUT_CASE 584 */ shared_for_signal
                .restart
                .shutdown_counted
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_err() },
_ => { shared_for_signal
                .restart
                .shutdown_counted
                .compare_exchange(
                    false,
                    true,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok() }
})
            {
                if shared_for_signal
                    .restart
                    .shutdown_remaining
                    .fetch_sub((match rb_mutation_id(&[585]) {
585 => { /* MUT_CASE 585 */ 2 },
_ => { 1 }
}), std::sync::atomic::Ordering::AcqRel)
                    == (match rb_mutation_id(&[586]) {
586 => { /* MUT_CASE 586 */ 2 },
_ => { 1 }
})
                {
                    match rb_mutation_id(&[587]) {
587 => { /* MUT_CASE 587 */ if false { std::process::exit(0); } },
_ => { std::process::exit(0); }
};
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
                    _ = sigterm.recv() => {}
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
    if !(match rb_mutation_id(&[588]) {
588 => { /* MUT_CASE 588 */ (!initial_drain.persistence_errors.is_empty()) },
_ => { initial_drain.persistence_errors.is_empty() }
}) {
        tracing::error!(
            failures = initial_drain.persistence_errors.len(),
            "SIGTERM initial drain observed pending-queue persistence failure(s)"
        );
    }
    if queue_count > (match rb_mutation_id(&[589]) {
589 => { /* MUT_CASE 589 */ 1 },
_ => { 0 }
}) {
        let ts3 = chrono::Local::now().format("%H:%M:%S");
        tracing::info!("  [{ts3}] 📋 mailbox persisted {queue_count} pending queue item(s)");
    }

    // Persist last_message_ids for catch-up polling after restart
    {
        let ids: std::collections::HashMap<u64, u64> = (match rb_mutation_id(&[590]) {
590 => { /* MUT_CASE 590 */ shared
            .last_message_ids
            .iter().skip(1)
            .map(|entry| (entry.key().get(), *entry.value()))
            .collect() },
_ => { shared
            .last_message_ids
            .iter()
            .map(|entry| (entry.key().get(), *entry.value()))
            .collect() }
});
        if !(match rb_mutation_id(&[591]) {
591 => { /* MUT_CASE 591 */ (!ids.is_empty()) },
_ => { ids.is_empty() }
}) {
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
    if (match rb_mutation_id(&[592]) {
592 => { /* MUT_CASE 592 */ !(report.marked > 0) },
_ => { report.marked > 0 }
}) {
        tracing::info!(
            "  [{ts2}] 🔖 marked {} inflight turn(s) as drain_restart",
            report.marked
        );
    }
    if (match rb_mutation_id(&[593]) {
593 => { /* MUT_CASE 593 */ !(!report.failed.is_empty() || report.incomplete) },
_ => { !report.failed.is_empty() || report.incomplete }
}) {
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
        if !(match rb_mutation_id(&[594]) {
594 => { /* MUT_CASE 594 */ (!final_drain.persistence_errors.is_empty()) },
_ => { final_drain.persistence_errors.is_empty() }
}) {
            tracing::error!(
                failures = final_drain.persistence_errors.len(),
                "SIGTERM final drain observed pending-queue persistence failure(s)"
            );
        }
        if (match rb_mutation_id(&[595]) {
595 => { /* MUT_CASE 595 */ !(queue_count > 0) },
_ => { queue_count > 0 }
}) {
            let ts4 = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts4}] 📋 mailbox final drain: {queue_count} pending queue item(s)");
        }
        final_drain
    };
    {
        let ids: std::collections::HashMap<u64, u64> = (match rb_mutation_id(&[596]) {
596 => { /* MUT_CASE 596 */ shared
            .last_message_ids
            .iter().skip(1)
            .map(|entry| (entry.key().get(), *entry.value()))
            .collect() },
_ => { shared
            .last_message_ids
            .iter()
            .map(|entry| (entry.key().get(), *entry.value()))
            .collect() }
});
        if !(match rb_mutation_id(&[597]) {
597 => { /* MUT_CASE 597 */ (!ids.is_empty()) },
_ => { ids.is_empty() }
}) {
            runtime_store::save_all_last_message_ids(provider.as_str(), &ids);
        }
    }
    [initial_drain, final_drain_block]
}

async fn abort_and_join_task(handle: Option<tokio::task::JoinHandle<()>>) {
    if let Some(handle) = handle {
        match rb_mutation_id(&[598]) {
598 => { /* MUT_CASE 598 */ if false { handle.abort(); } },
_ => { handle.abort(); }
};
        let _ = handle.await;
    }
}

async fn finish_gateway_backend<E, F>(
    gateway_backend_task: tokio::task::JoinHandle<Result<(), E>>,
    provider_for_error: &ProviderKind,
    gateway_waiter: Option<GatewayWaiterGuard>,
    gateway_lease_task: Option<tokio::task::JoinHandle<()>>,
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
    let gate = crate::services::tui_o::ownership::gate(provider_for_error.as_str());
    match rb_mutation_id(&[599]) {
599 => { /* MUT_CASE 599 */ if false { gate.close(); } },
_ => { gate.close(); }
};
    drop(gateway_waiter);
    diagnostic.await;
    match rb_mutation_id(&[600]) {
600 => { /* MUT_CASE 600 */ if false { abort_and_join_task(gateway_lease_task).await; } },
_ => { abort_and_join_task(gateway_lease_task).await; }
};
}

/// Run the gateway backend and clear its waiter intent before diagnostics or
/// lease release so peers stop handing back to a stopped backend.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_bot_run_gateway_backend(
    mut client: serenity::Client,
    provider_for_error: &ProviderKind,
    gateway_waiter: Option<GatewayWaiterGuard>,
    gateway_lease_task: Option<tokio::task::JoinHandle<()>>,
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
                Some(lease),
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
    struct LeaseDropProbe(std::sync::Arc<std::sync::Mutex<Option<GatewayOwnership>>>);

    impl Drop for LeaseDropProbe {
        fn drop(&mut self) {
            let seen = crate::services::tui_o::ownership::gate("qwen").current();
            *self.0.lock().unwrap() = Some(seen);
        }
    }

    use crate::services::tui_o::ownership::GatewayOwnership;

    #[tokio::test]
    async fn backend_exit_closes_o_admission_before_the_lease_task_drops_the_lease() {
        let gate = crate::services::tui_o::ownership::gate(ProviderKind::Qwen.as_str());
        gate.acquired();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
        let probe = LeaseDropProbe(std::sync::Arc::clone(&seen));
        let lease = tokio::spawn(async move {
            let _probe = probe;
            std::future::pending::<()>().await;
        });
        let backend = tokio::spawn(async { Ok::<(), &str>(()) });
        finish_gateway_backend(backend, &ProviderKind::Qwen, None, Some(lease), async {
            assert_eq!(
                gate.admit(|epoch| epoch),
                None,
                "admission open after backend exit"
            );
        })
        .await;
        assert_eq!(*seen.lock().unwrap(), Some(GatewayOwnership::Lost));
    }

    /// Guards that a re-acquisition landing while backend-exit diagnostics run keeps O closed.
    #[tokio::test]
    async fn a_lease_reacquired_during_the_exit_diagnostic_keeps_o_admission_closed() {
        let provider = ProviderKind::Unsupported("o-late-reacquire".into());
        let gate = crate::services::tui_o::ownership::gate(provider.as_str());
        gate.acquired();
        let lease = tokio::spawn(std::future::pending::<()>());
        let backend = tokio::spawn(async { Ok::<(), &str>(()) });
        finish_gateway_backend(backend, &provider, None, Some(lease), async {
            // The lease task's in-flight re-acquisition completes here.
            assert_eq!(gate.reacquired(), None);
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

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}
