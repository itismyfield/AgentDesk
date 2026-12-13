//! Native boot custody settles before this runtime opens any intake surface.
use super::*;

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
) -> bool {
    #[cfg(unix)]
    if *provider == ProviderKind::Claude {
        use crate::services::discord::turn_finalizer::native_effects::ChannelOwners;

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
            let activated = tokio::task::spawn_blocking(move || {
                use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
                let root = ActivationRoot::activate(&owned, &base, &namespace, || {
                    settlement_boot::legacy_quiescent(&owned, &base, &namespace)
                })?;
                let protected = root.protected_channels()?;
                Ok::<_, crate::services::turn_orchestrator::native_settlement::StoreError>((
                    ChannelOwners::new(root)?,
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
    super::super::super::inflight::reap_inflight_rows_at_boot_blocking(
        provider,
        shared.pg_pool.clone(),
        Default::default(),
    )
    .await;
    true
}

#[cfg(unix)]
pub(super) mod settlement_boot {
    use crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot;
    use std::path::Path;

    pub(in crate::services::discord) fn legacy_quiescent(
        owned: &OwnedRuntimeRoot,
        base: &Path,
        namespace: &str,
    ) -> Result<(), String> {
        use crate::services::discord::inflight::native_activation_custody;
        use crate::services::provider::ProviderKind;
        use crate::services::tui_input::human_frame::history::v2::native::{
            Disposition, Settlement, legacy_activation_records,
        };
        use crate::services::tui_o::writer::host::process_readiness;
        use crate::services::turn_orchestrator::native_settlement::boot::{
            confirm_legacy_file, legacy_queue_quiescent,
        };

        let base = base.canonicalize().map_err(|error| error.to_string())?;
        if !owned.covers(&base) || !namespace.starts_with("claude/") {
            return Err("legacy native settlement scope mismatch".into());
        }
        let history_path = base.join("runtime/injected_frames.json");
        let history = match std::fs::symlink_metadata(&history_path) {
            Ok(metadata) if metadata.is_file() => {
                if history_path
                    .canonicalize()
                    .map_err(|error| error.to_string())?
                    != history_path
                {
                    return Err("legacy native history not owned".into());
                }
                let history = legacy_activation_records(&history_path, "claude")?;
                confirm_legacy_file(&base, &history_path)?;
                history
            }
            Ok(_) => return Err("legacy native history not a file".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.to_string()),
        };
        let custody = native_activation_custody(owned, &base, &ProviderKind::Claude)?;
        let writer = process_readiness();
        let complete = |saved: &Settlement| {
            if saved.not_sent() {
                return saved.outcome.is_none()
                    && !saved.cleanup_complete
                    && saved.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
                    && !saved.extra.contains_key("control_intent");
            }
            saved.cleanup_complete
                && saved
                    .outcome
                    .as_ref()
                    .is_some_and(|outcome| match &outcome.disposition {
                        Disposition::WithdrawnNotExecuted => saved.withdrawal_notice,
                        Disposition::TransferredUnverified => false,
                        _ => true,
                    })
        };
        let outstanding =
            |channel| format!("legacy native settlement still owes work in channel {channel}");
        let same_identity = |current: &Settlement, captured: &Settlement| {
            let (exact, old) = (&current.ticket, &captured.ticket);
            exact.channel_id == old.channel_id
                && exact.key == old.key
                && exact.owning_episode == old.owning_episode
                && exact.extra == old.extra
                && old
                    .source
                    .as_ref()
                    .is_none_or(|source| exact.source.as_ref() == Some(source))
                && captured
                    .outcome
                    .as_ref()
                    .is_none_or(|outcome| current.outcome.as_ref() == Some(outcome))
                && (!captured.not_sent() || current.not_sent())
                && (captured.extra.get("any_key") != Some(&serde_json::Value::Bool(true))
                    || !current.not_sent())
        };
        let mut exact = std::collections::BTreeMap::new();
        let key = |scope: &str, saved: &Settlement| {
            serde_json::to_string(&saved.ticket.key)
                .map(|attempt| (scope.to_owned(), saved.ticket.channel_id, attempt))
                .map_err(|error| error.to_string())
        };
        for record in &history {
            let saved = &record.settlement;
            let channel = saved.ticket.channel_id;
            if writer.is_hosted(channel)
                || !complete(saved)
                || exact
                    .insert(key(&record.namespace, saved)?, saved)
                    .is_some()
            {
                return Err(outstanding(channel));
            }
        }
        for record in custody.iter().filter(|row| complete(&row.settlement)) {
            let saved = &record.settlement;
            match exact.entry(key(&record.namespace, saved)?) {
                std::collections::btree_map::Entry::Occupied(mut current) => {
                    if !same_identity(current.get(), saved) {
                        if !same_identity(saved, current.get()) {
                            return Err(outstanding(saved.ticket.channel_id));
                        }
                        current.insert(saved);
                    }
                }
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(saved);
                }
            }
        }
        for record in &custody {
            let saved = &record.settlement;
            let channel = saved.ticket.channel_id;
            let captured = exact.get(&key(&record.namespace, saved)?);
            if writer.is_hosted(channel)
                || !captured.is_some_and(|current| same_identity(current, saved))
            {
                return Err(outstanding(channel));
            }
        }
        let settled = exact
            .into_iter()
            .filter(|((scope, _, _), _)| scope == namespace)
            .map(|(_, saved)| (saved.ticket.channel_id, saved.ticket.key.clone()))
            .collect::<Vec<_>>();
        legacy_queue_quiescent(owned, &base, namespace, &settled, |channel| {
            writer.is_hosted(channel)
        })
    }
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
    let stop_requested = |sigterm: &tokio::sync::watch::Receiver<bool>| {
        *sigterm.borrow() || shared.restart.shutting_down.load(Ordering::SeqCst)
    };
    let mut held = 0u64;
    let mut next_warning = tokio::time::Instant::now();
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
                return true;
            }
            NativeBoot::Refused(error) => {
                boot_hold::hold(provider.as_str(), "native_boot_refused", &error);
                boot_sigterm::release_boot_slot(shared, || *sigterm.borrow());
                return false;
            }
            NativeBoot::RestoreHeld(error) => error,
        };
        held += 1;
        boot_hold::hold(provider.as_str(), "native_boot_restore_held", &error);
        let now = tokio::time::Instant::now();
        if now >= next_warning {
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
            () = tokio::time::sleep(interval) => {}
            () = boot_sigterm::signalled(&mut sigterm) => {}
        }
        if stop_requested(&sigterm) {
            boot_sigterm::stop_before_start(shared, *sigterm.borrow());
            return false;
        }
    }
}

#[cfg(all(test, unix))]
pub(in crate::services::discord) use settlement_boot::legacy_quiescent;

#[cfg(all(test, unix))]
#[path = "native_input_tests.rs"]
mod tests;
