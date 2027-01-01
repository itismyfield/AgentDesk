use super::super::recovery::session_reader::reconnect_restarted_sessions_with_shared;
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
            (shared.runtime_ports.observe)(
                shared,
                ChannelId::new(channel),
                Path::new(&binding.output_path),
            );
        }
    }
    structured_source_phase(shared).await;
}

async fn structured_source_phase(shared: &Arc<SharedData>) {
    use super::super::{
        agy_delivery::autonomous::relay_logs, previous_provider_session::channel_transcript,
        subagent_events::native_session,
    };
    static TRANSCRIPTS: LazyLock<dashmap::DashMap<PathBuf, PathBuf>> =
        LazyLock::new(dashmap::DashMap::new);
    (shared.runtime_ports.start_observing)();
    for (channel, log) in relay_logs(shared.provider.as_str()) {
        let known = TRANSCRIPTS.get(&log).map(|path| path.clone());
        let source = if shared.provider == ProviderKind::Codex {
            Some(log)
        } else if known.is_some() {
            known
        } else {
            let find = move || {
                let (session, cwd) = native_session(&log).ok()??;
                let path =
                    channel_transcript(&ProviderKind::Claude, channel, &session, Some(&cwd))?;
                TRANSCRIPTS.insert(log, path.clone());
                Some(path)
            };
            tokio::task::spawn_blocking(find).await.ok().flatten()
        };
        if let Some(source) = source {
            (shared.runtime_ports.observe)(shared, ChannelId::new(channel), &source);
        }
    }
}

pub(super) async fn codex_source_phase(
    target: &Arc<SharedData>,
    next_rehydrate: &mut tokio::time::Instant,
) {
    let shared = target.clone();
    rehydrate_when_due(ProviderKind::Codex, next_rehydrate, move |provider| {
        crate::services::tui_prompt_dedupe::resolve_pending_codex_sources();
        reconnect_restarted_sessions_with_shared(&shared, provider);
    })
    .await;
    structured_source_phase(target).await;
}
