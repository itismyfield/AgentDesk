use super::super::recovery_engine::session_reader::reconnect_restarted_sessions_with_shared;
use super::*;
use crate::services::claude_tui::hook_server;

async fn rehydrate_when_due(
    provider: ProviderKind,
    next_rehydrate: &mut tokio::time::Instant,
    pass: impl FnOnce(&ProviderKind) + Send + 'static,
) {
    let now = tokio::time::Instant::now();
    if now < *next_rehydrate {
        return;
    }
    let name = provider.as_str().to_owned();
    if let Err(error) = tokio::task::spawn_blocking(move || pass(&provider)).await {
        tracing::warn!(
            provider = name,
            %error,
            "TUI binding rehydrate task panicked or was cancelled"
        );
    }
    *next_rehydrate = now + CLAUDE_IDLE_REHYDRATE_POLL_INTERVAL;
}

pub(super) async fn claude_rehydrate_source_phase(
    shared: &Arc<SharedData>,
    next_rehydrate: &mut tokio::time::Instant,
) {
    let shared = shared.clone();
    rehydrate_when_due(ProviderKind::Claude, next_rehydrate, move |provider| {
        hook_server::retry_deferred_claude_adoptions();
        reconnect_restarted_sessions_with_shared(&shared, provider);
        hook_server::mark_boot_discovery_complete();
    })
    .await;
}

pub(super) async fn claude_source_phase(shared: &Arc<SharedData>) {
    for (tmux_session_name, binding) in
        crate::services::tui_prompt_dedupe::runtime_bindings_for_kind(RuntimeHandoffKind::ClaudeTui)
    {
        if let Some(channel) =
            crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(&tmux_session_name)
                .filter(|channel| {
                    crate::services::session_host::thread_host::current_execution_cached(*channel)
                        .endpoint()
                        .is_some()
                })
        {
            super::super::subagent_card::observe(
                shared,
                ChannelId::new(channel),
                Path::new(&binding.output_path),
            );
        }
    }
}

pub(super) async fn codex_source_phase(
    shared: &Arc<SharedData>,
    next_rehydrate: &mut tokio::time::Instant,
) {
    let shared = shared.clone();
    rehydrate_when_due(ProviderKind::Codex, next_rehydrate, move |provider| {
        crate::services::tui_prompt_dedupe::resolve_pending_codex_sources();
        reconnect_restarted_sessions_with_shared(&shared, provider);
    })
    .await;
}
