use super::super::task_supervisor;
use super::*;

/// The runtime the one Codex relay serves: the latest to start it, held weakly so a replaced
/// runtime is not kept alive by the relay.
#[cfg(unix)]
static CODEX_RELAY_TARGET: Mutex<std::sync::Weak<SharedData>> = Mutex::new(std::sync::Weak::new());

#[cfg(unix)]
fn codex_relay_target() -> Option<Arc<SharedData>> {
    let target = CODEX_RELAY_TARGET.lock();
    target
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .upgrade()
}

#[cfg(unix)]
pub(super) fn spawn_codex_idle_rollout_relay(shared: Arc<SharedData>) {
    // Retargeted before the started check, so a later runtime takes over the one running relay.
    *CODEX_RELAY_TARGET
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&shared);
    drop(shared);
    if CODEX_IDLE_ROLLOUT_RELAY_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    task_supervisor::spawn_observed(
        "codex_idle_rollout_relay",
        async move {
            let mut next_rehydrate = tokio::time::Instant::now();

            loop {
                let Some(shared) = codex_relay_target() else {
                    tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
                    continue;
                };
                // A reservation that never settled still relays what it held.
                crate::services::tui_prompt_dedupe::drain_expired_handoffs();

                super::source_tick::codex_source_phase(&shared, &mut next_rehydrate).await;

                drop(shared);
                tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
            }
        }
        .instrument(tracing::info_span!(
            "codex_idle_rollout_relay",
            provider = ProviderKind::Codex.as_str(),
            runtime_kind = RuntimeHandoffKind::CodexTui.as_str(),
        )),
    );
}
