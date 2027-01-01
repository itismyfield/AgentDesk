use crate::services::chat::{Arc, Ordering, ProviderKind, SharedData};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
const NATIVE_RESTORE_RETRY_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(unix)]
const NATIVE_RESTORE_WARN_INTERVAL: Duration = Duration::from_secs(60);

#[cfg(unix)]
#[derive(Debug)]
pub enum NativeBoot {
    Ready,
    RestoreHeld(String),
    Refused(String),
}

pub async fn prepare_native_boot(shared: &Arc<SharedData>, provider: &ProviderKind) -> bool {
    if crate::services::agy_acp::dialect::Dialect::named(provider.as_str()).is_none() {
        return true;
    }
    #[cfg(windows)]
    {
        use crate::services::chat::agy_delivery::scan_recorded_custody;
        if shared.restart.reconcile_done.load(Ordering::Acquire) {
            return false;
        }
        let scan = tokio::task::spawn_blocking(|| {
            let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
            scan_recorded_custody(&root).map_err(|error| format!("{}: {error:?}", root.display()))
        });
        if let Err(error) = scan.await.unwrap_or_else(|error| Err(error.to_string())) {
            tracing::error!(%error, "recorded input custody scan unavailable");
            eprintln!("  ✖ 런타임 폴더를 확인하지 못해 서버를 끝냅니다: {error}");
            std::process::exit(1);
        }
    }
    #[cfg(unix)]
    {
        use crate::services::chat::shared_state::ChannelOwners;

        let sigterm = crate::services::chat::recovery::boot::sigterm::watch();
        let attempt = || async move {
            if shared.restart.reconcile_done.load(Ordering::Acquire) {
                return NativeBoot::Refused("native intake already open".into());
            }
            let Some(owned) = shared.restart.replay_restart.get().cloned() else {
                return NativeBoot::Refused("native singleton root unavailable".into());
            };
            let Some(base) = crate::services::chat::runtime_store::agentdesk_root() else {
                return NativeBoot::Refused("native boot root unavailable".into());
            };
            let namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
            let provider = provider.clone();
            let activated = tokio::task::spawn_blocking(move || {
                use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
                let root = ActivationRoot::activate(&owned, &base, &namespace)?;
                let active = ChannelOwners::new(root)?.enable_clear();
                let custody =
                    crate::services::chat::agy_delivery::boot_recovery::scan_journal_custody(
                        &provider,
                    );
                Ok::<_, crate::services::turn_orchestrator::native_settlement::StoreError>((
                    active, custody,
                ))
            })
            .await;
            let active = match activated {
                Ok(Ok((active, Ok(())))) => active,
                Ok(Ok((_, Err(error)))) => return NativeBoot::Refused(error),
                Ok(Err(
                    crate::services::turn_orchestrator::native_settlement::StoreError::Unconfirmed(
                        error,
                    ),
                )) => {
                    return NativeBoot::RestoreHeld(error);
                }
                Ok(Err(error)) => return NativeBoot::Refused(format!("{error:?}")),
                Err(error) => return NativeBoot::Refused(error.to_string()),
            };
            if shared.restart.native_channel_owners.set(active).is_err() {
                return NativeBoot::Refused("native channel owner already started".into());
            }
            NativeBoot::Ready
        };
        if !await_native_boot(
            provider,
            shared,
            sigterm,
            NATIVE_RESTORE_RETRY_INTERVAL,
            attempt,
        )
        .await
        {
            return false;
        }
    }
    if let (Some(pool), Some(root)) = (&shared.pg_pool, crate::config::runtime_root()) {
        use crate::services::chat::{agy_delivery::boot_recovery::RecoveryScope, mailbox_probe};
        let scope = RecoveryScope {
            root: &root,
            pool,
            provider,
            token_hash: &shared.token_hash,
        };
        let running = |channel| mailbox_probe::channel_runs_turn(shared, channel);
        if let Err(error) = scope.settle_interrupted_turns(running).await {
            tracing::warn!(%error, "interrupted session recovery incomplete");
        }
    }
    true
}

#[cfg(unix)]
async fn reconnect(shared: &Arc<SharedData>, provider: &ProviderKind) -> bool {
    let Some(pool) = &shared.pg_pool else {
        return true;
    };
    if !provider.supports_tui_hosting() {
        return true;
    }
    if let Some(owners) = shared.restart.native_channel_owners.get() {
        owners.restore_detached(pool).await;
    }
    let shared = shared.clone();
    let provider = provider.clone();
    tokio::task::spawn_blocking(move || {
        crate::services::chat::recovery::session_reader::reconnect_restarted_sessions_forced(
            &shared, &provider,
        )
    })
    .await
    .is_ok()
}

#[cfg(unix)]
pub async fn await_native_boot<F, Fut>(
    provider: &ProviderKind,
    shared: &Arc<SharedData>,
    mut sigterm: tokio::sync::watch::Receiver<bool>,
    interval: Duration,
    mut attempt: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = NativeBoot>,
{
    use crate::services::chat::recovery::boot::sigterm;
    use crate::services::chat::status::boot_hold;
    use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};
    let _restore =
        crate::services::chat::queue::input_owner::restart_gate::BootRestore::begin(shared);
    let stop_requested = |sigterm: &tokio::sync::watch::Receiver<bool>| {
        *sigterm.borrow() || shared.restart.shutting_down.load(Ordering::SeqCst)
    };
    let cap = Duration::from_secs(300);
    let began = tokio::time::Instant::now();
    let deadline = began + cap;
    let mut held = 0u64;
    let mut next_warning = began;
    loop {
        let outcome = attempt().await;
        if stop_requested(&sigterm) {
            sigterm::stop_before_start(shared, *sigterm.borrow());
            return false;
        }
        let error = match outcome {
            NativeBoot::Ready => {
                boot_hold::release(provider.as_str());
                if held > 0 {
                    tracing::info!(
                        provider = provider.as_str(),
                        held,
                        "native boot restore completed after retry; runtime startup resumes"
                    );
                }
                return reconnect(shared, provider).await;
            }
            NativeBoot::Refused(error) => {
                tracing::error!(provider = provider.as_str(), ?error, "native boot refused");
                boot_hold::hold(provider.as_str(), "native_boot_refused", &error);
                sigterm::release_boot_slot(shared, || *sigterm.borrow());
                return false;
            }
            NativeBoot::RestoreHeld(error) => error,
        };
        held += 1;
        boot_hold::hold(provider.as_str(), "native_boot_restore_held", &error);
        let now = tokio::time::Instant::now();
        if now < deadline && now >= next_warning {
            next_warning = now + NATIVE_RESTORE_WARN_INTERVAL;
            tracing::warn!(
                provider = provider.as_str(),
                %error,
                held,
                retry_secs = interval.as_secs(),
                "native boot restore held before intake; retrying (runtime and gateway lease wait)"
            );
        }
        tokio::select! {
            () = tokio::time::sleep_until((now + interval).min(deadline)) => {}
            () = sigterm::signalled(&mut sigterm) => {}
        }
        if stop_requested(&sigterm) {
            sigterm::stop_before_start(shared, *sigterm.borrow());
            return false;
        }
        let elapsed = began.elapsed();
        let action = resolve(
            Failure::Transient(RetryBudget::Time { elapsed, cap }),
            |alarm| {
                tracing::warn!(
                    provider = provider.as_str(), %error, ?alarm, held,
                    elapsed_secs = elapsed.as_secs(),
                    "native boot restore retry cap reached; custody retained"
                );
            },
        );
        if action == Disposition::Halt {
            boot_hold::hold(provider.as_str(), "native_boot_restore_capped", &error);
            sigterm::release_boot_slot(shared, || *sigterm.borrow());
            return false;
        }
    }
}

#[cfg(all(test, windows))]
#[path = "boot_native/windows_tests"]
mod windows_tests {
    #[tokio::test]
    async fn refused_runtime_root_names_the_reason_and_exits_nonzero() {
        const ROLE: &str = "ADK_TEST_REFUSED_ROOT";
        if std::env::var_os(ROLE).is_some() {
            let shared = crate::services::chat::make_shared_data_for_tests();
            let booted = &shared.restart.reconcile_done;
            booted.store(false, super::Ordering::Release);
            let provider = crate::domain::provider::ProviderKind::Claude;
            super::prepare_native_boot(&shared, &provider).await;
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let blocked = root.path().join("not-a-directory");
        std::fs::write(&blocked, "").unwrap();
        let name = format!(
            "{}::refused_runtime_root_names_the_reason_and_exits_nonzero",
            module_path!().split_once("::").unwrap().1
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(ROLE, "1")
            .env("AGENTDESK_ROOT_DIR", &blocked)
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{printed}");
        assert!(
            printed.contains(&blocked.display().to_string())
                && printed.contains("invalid agy delivery directory"),
            "{printed}"
        );
    }
}
