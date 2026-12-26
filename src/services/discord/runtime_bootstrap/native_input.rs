use super::*;
#[cfg(unix)]
use crate::services::discord::turn_finalizer::native_prepare as settlement_boot;

#[cfg(unix)]
const NATIVE_RESTORE_RETRY_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(unix)]
const NATIVE_RESTORE_WARN_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(super) enum NativeBoot {
    Ready,
    RestoreHeld(String),
    Refused(String),
}

pub(in crate::services::discord::runtime_bootstrap) async fn prepare_native_boot(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    #[cfg(unix)] clear_ports: fn()
        -> adk_discord::services::discord::shared_state::NativeClearPorts,
) -> bool {
    #[cfg(unix)]
    if matches!(
        provider,
        ProviderKind::Claude | ProviderKind::Codex | ProviderKind::Antigravity
    ) {
        let sigterm = super::super::boot_sigterm::watch();
        let attempt = || activate_native_owners(shared, provider, Some(clear_ports));
        return await_native_boot(
            provider,
            shared,
            sigterm,
            NATIVE_RESTORE_RETRY_INTERVAL,
            attempt,
        )
        .await;
    }
    #[cfg(not(unix))]
    if *provider == ProviderKind::Antigravity {
        let booted = activate_native_owners(shared, provider, None).await;
        if !matches!(booted, NativeBoot::Ready) {
            tracing::error!(?booted, "agy native boot held; agy input stays closed");
            return false;
        }
    }
    true
}

pub(super) async fn activate_native_owners(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    clear_ports: Option<fn() -> adk_discord::services::discord::shared_state::NativeClearPorts>,
) -> NativeBoot {
    use adk_discord::services::discord::shared_state::ChannelOwners;
    if shared.restart.reconcile_done.load(Ordering::Acquire) {
        return NativeBoot::Refused("native intake already open".into());
    }
    let Some(owned) = shared.restart.replay_restart.get().cloned() else {
        return NativeBoot::Refused("native singleton root unavailable".into());
    };
    let Some(base) = crate::services::discord::runtime_store::agentdesk_root() else {
        return NativeBoot::Refused("native boot root unavailable".into());
    };
    let namespace = format!("{}/{}", provider.as_str(), shared.token_hash);
    let provider = provider.clone();
    let activated = tokio::task::spawn_blocking(move || {
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        let root = ActivationRoot::activate_with(&owned, &base, &namespace, |active| {
            #[cfg(unix)]
            if provider == ProviderKind::Claude {
                return settlement_boot::adopt_legacy(active);
            }
            let _ = active;
            Ok(())
        })?;
        let active = ChannelOwners::new(root)?;
        let active = match clear_ports {
            Some(ports) => active.with_clear_ports(ports()),
            None => active,
        };
        let custody =
            crate::services::tui_o::writer::agy_delivery::boot_recovery::scan_journal_custody(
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
            crate::services::turn_orchestrator::native_settlement::StoreError::Unconfirmed(error),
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
}

#[cfg(unix)]
async fn reconnect(shared: &Arc<SharedData>, provider: &ProviderKind) -> bool {
    if shared.pg_pool.is_none() || !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return true;
    }
    let shared = shared.clone();
    let provider = provider.clone();
    tokio::task::spawn_blocking(move || {
        crate::services::discord::recovery_engine::herdr_reader::reconnect_restarted_herdr_forced(
            &shared, &provider,
        )
    })
    .await
    .is_ok()
}

#[cfg(unix)]
pub(super) async fn await_native_boot<F, Fut>(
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
    use super::super::boot_sigterm;
    use crate::services::discord::health::boot_hold;
    use adk_failure_policy::{Disposition, Failure, RetryBudget, resolve};
    let _restore =
        crate::services::discord::queue_io::input_owner::restart_gate::BootRestore::begin(shared);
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
            boot_sigterm::stop_before_start(shared, *sigterm.borrow());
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
                boot_sigterm::release_boot_slot(shared, || *sigterm.borrow());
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
            () = boot_sigterm::signalled(&mut sigterm) => {}
        }
        if stop_requested(&sigterm) {
            boot_sigterm::stop_before_start(shared, *sigterm.borrow());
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
            boot_sigterm::release_boot_slot(shared, || *sigterm.borrow());
            return false;
        }
    }
}

#[cfg(all(test, unix))]
#[path = "native_input_tests.rs"]
mod tests;

#[cfg(test)]
mod agy_boot_tests {
    use super::*;
    use crate::services::discord::runtime_store::durable_publish::flush_probe::{
        Plan, Step, Watch,
    };
    use crate::services::tui_o::writer::agy_delivery::idle_scan_complete;

    #[tokio::test]
    async fn a_failed_native_write_holds_agy_input_until_a_write_succeeds() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let base = root.path().canonicalize().unwrap();
        let runtime = crate::config::runtime_root().unwrap();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        let provider = ProviderKind::Antigravity;
        Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
        let authority = crate::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        assert!(shared.restart.replay_restart.set(authority).is_ok());
        shared
            .restart
            .reconcile_done
            .store(false, Ordering::Release);
        let fail = || Plan {
            fail: vec![Step::FileSync],
            block: None,
        };
        let failing = (Watch::new(root.path(), fail()), Watch::new(&base, fail()));
        let held = activate_native_owners(&shared, &provider, None).await;
        assert!(!matches!(held, NativeBoot::Ready), "{held:?}");
        assert!(shared.restart.native_channel_owners.get().is_none());
        assert!(!idle_scan_complete(&runtime));
        drop(failing);
        let ready = activate_native_owners(&shared, &provider, None).await;
        assert!(matches!(ready, NativeBoot::Ready), "{ready:?}");
        assert!(shared.restart.native_channel_owners.get().is_some());
        assert!(idle_scan_complete(&runtime));
    }
}
