//! Native boot custody settles before this runtime opens any intake surface.
use super::*;
#[cfg(unix)]
use crate::services::discord::turn_finalizer::native_prepare as settlement_boot;

/// Retry interval while a native boot restore is held.
#[cfg(unix)]
const NATIVE_RESTORE_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// Repeat interval of the held-restore warning.
#[cfg(unix)]
const NATIVE_RESTORE_WARN_INTERVAL: Duration = Duration::from_secs(60);

/// One native boot preparation attempt.
#[cfg(unix)]
#[derive(Debug)]
pub(super) enum NativeBoot {
    Ready,
    /// Restore did not finish (e.g. "native control history busy"); part of it may be done,
    /// and the next attempt re-reads history, custody and ledger to settle the rest.
    RestoreHeld(String),
    /// Preparation or the boot reaper refused; retried only by a new process.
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
        use adk_discord::services::discord::shared_state::ChannelOwners;

        let sigterm = super::super::boot_sigterm::watch();
        let attempt = || async move {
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
            let legacy = *provider == ProviderKind::Claude;
            let activated = tokio::task::spawn_blocking(move || {
                use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
                let root = ActivationRoot::activate_with(&owned, &base, &namespace, |active| {
                    if legacy {
                        settlement_boot::adopt_legacy(active)
                    } else {
                        Ok(())
                    }
                })?;
                let protected = root.protected_channels()?;
                Ok::<_, crate::services::turn_orchestrator::native_settlement::StoreError>((
                    ChannelOwners::new(root)?.with_clear_ports(clear_ports()),
                    protected,
                ))
            })
            .await;
            let (active, protected) = match activated {
                Ok(Ok(active)) => active,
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
            let reaped = super::super::super::inflight::reap_inflight_rows_at_boot_blocking(
                provider,
                shared.pg_pool.clone(),
                protected,
            )
            .await;
            if !reaped.native_preparation_complete() {
                return NativeBoot::Refused("reaper preparation incomplete".into());
            }
            if shared.restart.native_channel_owners.set(active).is_err() {
                return NativeBoot::Refused("native channel owner already started".into());
            }
            NativeBoot::Ready
        };
        return await_native_boot(
            provider,
            shared,
            sigterm,
            NATIVE_RESTORE_RETRY_INTERVAL,
            attempt,
        )
        .await;
    }
    #[cfg(unix)]
    let _restore =
        crate::services::discord::queue_io::input_owner::restart_gate::BootRestore::begin(shared);
    super::super::super::inflight::reap_inflight_rows_at_boot_blocking(
        provider,
        shared.pg_pool.clone(),
        Default::default(),
    )
    .await;
    true
}

#[cfg(unix)]
async fn reconnect(shared: &Arc<SharedData>, provider: &ProviderKind) -> bool {
    if shared.pg_pool.is_none() || !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return true;
    }
    let shared = shared.clone();
    let provider = provider.clone();
    tokio::task::spawn_blocking(move||crate::services::discord::recovery_engine::herdr_reader::reconnect_restarted_herdr_with_shared(&shared,&provider)).await.is_ok()
}

/// Repeats `attempt` while restore is held, so a transient hold cannot drop the runtime and its
/// gateway waiter; outcomes go to health. `true` once ready, `false` on refusal or shutdown.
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
        // An attempt that finished after the shutdown request starts nothing, even when ready.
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
