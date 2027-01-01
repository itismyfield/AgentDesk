use super::super::agy_delivery::autonomous::relay_logs;
use super::super::recovery::session_reader::reconnect_restarted_sessions_with_shared;
use super::*;
use crate::services::claude_tui::hook_server;
use std::collections::HashMap;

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

pub(super) async fn claude_source_phase(shared: &Arc<SharedData>, known: &mut Transcripts) {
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
    for (channel, transcript) in structured_transcripts(known).await {
        (shared.runtime_ports.observe)(shared, ChannelId::new(channel), &transcript);
    }
}

pub(super) type Transcripts = HashMap<PathBuf, PathBuf>;

async fn structured_transcripts(known: &mut Transcripts) -> Vec<(u64, PathBuf)> {
    use super::super::previous_provider_session::channel_transcript;
    use super::super::subagent_events::native_session;
    let logs = relay_logs(ProviderKind::Claude.as_str());
    known.retain(|log, _| logs.iter().any(|(_, live)| live == log));
    let mut found = Vec::new();
    for (channel, log) in logs {
        if !known.contains_key(&log) {
            let source = log.clone();
            let find = move || {
                let (session, cwd) = native_session(&source).ok()??;
                channel_transcript(&ProviderKind::Claude, channel, &session, Some(&cwd))
            };
            if let Ok(Some(transcript)) = tokio::task::spawn_blocking(find).await {
                known.insert(log.clone(), transcript);
            }
        }
        found.extend(known.get(&log).map(|path| (channel, path.clone())));
    }
    found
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
    for (channel, log) in relay_logs(target.provider.as_str()) {
        (target.runtime_ports.observe)(target, ChannelId::new(channel), &log);
    }
}
