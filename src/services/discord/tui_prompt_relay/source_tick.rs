use super::super::recovery_engine::herdr_reader::reconnect_restarted_herdr_with_shared;
use super::*;
use crate::services::claude_tui::hook_server;
use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;

pub(super) const CLAUDE_IDLE_FRESH_TRANSCRIPT_LOOKBACK_BYTES: u64 = 65_536;

pub(super) struct ClaudeIdleSource {
    pub tmux_session_name: String,
    pub channel_id: ChannelId,
    pub binding: TuiRuntimeBinding,
    pub transcript_path: Option<PathBuf>,
}

pub(super) struct CodexResolvedSource {
    pub tmux_session_name: String,
    pub channel_id: ChannelId,
    pub binding: TuiRuntimeBinding,
    pub rollout_path: PathBuf,
    pub scan_legacy_inputs: bool,
}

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
        reconnect_restarted_herdr_with_shared(&shared, provider);
        hook_server::mark_boot_discovery_complete();
    })
    .await;
}

pub(super) async fn claude_source_phase(shared: &Arc<SharedData>) -> Vec<ClaudeIdleSource> {
    let mut candidates = Vec::new();
    for (tmux_session_name, binding) in
        super::background_child_completion::claude_bindings_after_child_completions(shared).await
    {
        let Some(channel_id) = owner_channel_for_tmux_session(
            shared,
            &ProviderKind::Claude,
            &tmux_session_name,
            RelayEmissionKind::Poll,
        ) else {
            // A verified hosted source can exist before its watcher is attached.
            if let Some(channel) =
                crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(
                    &tmux_session_name,
                )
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
            // #3018/#3306/#3656: registry miss ⇒ drop; chokepoint repairs.
            continue;
        };
        let transcript_turns =
            crate::services::tui_o::turn_mode::transcript_turns(channel_id.get());
        // Source publication keeps the existing EOF or bounded last-prompt boundary.
        let transcript_path =
            super::claude_source::resolved_claude_idle_relay_transcript_with_scan_offset(
                shared,
                &tmux_session_name,
                channel_id,
                &binding,
                |path| {
                    let eof = claude_tui_rehydrate_start_offset(path);
                    if transcript_turns {
                        return Some(eof);
                    }
                    match scan_claude_idle_transcript_for_last_prompt(
                        path,
                        eof.saturating_sub(CLAUDE_IDLE_FRESH_TRANSCRIPT_LOOKBACK_BYTES),
                    ) {
                        Ok(ClaudeIdleTranscriptScan::Prompt {
                            prompt_start_offset,
                            ..
                        }) => Some(prompt_start_offset),
                        Ok(
                            ClaudeIdleTranscriptScan::NoPrompt { offset }
                            | ClaudeIdleTranscriptScan::CompactionReanchor { offset },
                        ) => Some(offset),
                        Err(error) => {
                            tracing::debug!(%error, transcript_path = %path.display(),
                            "deferred Claude source registration until its initial prompt scan succeeds");
                            None
                        }
                    }
                },
            );
        if let Some(path) = transcript_path.as_deref() {
            super::super::subagent_card::observe(shared, channel_id, path);
        }
        if !transcript_turns {
            candidates.push(ClaudeIdleSource {
                tmux_session_name,
                channel_id,
                binding,
                transcript_path,
            });
        }
    }
    candidates
}

pub(super) async fn codex_source_phase(
    shared: &Arc<SharedData>,
    next_rehydrate: &mut tokio::time::Instant,
) -> Vec<CodexResolvedSource> {
    let shared_for_rehydrate = shared.clone();
    rehydrate_when_due(ProviderKind::Codex, next_rehydrate, move |provider| {
        crate::services::tui_prompt_dedupe::resolve_codex_claims();
        reconnect_restarted_herdr_with_shared(&shared_for_rehydrate, provider);
    })
    .await;

    let mut candidates = Vec::new();
    for (tmux_session_name, _) in
        crate::services::tui_prompt_dedupe::runtime_bindings_for_kind(RuntimeHandoffKind::CodexTui)
    {
        #[cfg(test)]
        super::codex_idle_rollout::note_poll(
            &tmux_session_name,
            super::codex_idle_rollout::PollNote::Visit,
        );
        let Some(channel_id) = owner_channel_for_tmux_session(
            shared,
            &ProviderKind::Codex,
            &tmux_session_name,
            RelayEmissionKind::Poll,
        ) else {
            // #3018/#3306/#3656: registry miss ⇒ drop; Codex repair-ineligible.
            continue;
        };
        let Some(binding) = resolved_codex_idle_relay_binding(&tmux_session_name, channel_id)
        else {
            continue;
        };
        let rollout_path = PathBuf::from(&binding.output_path);
        if !rollout_path.exists() {
            tracing::debug!(
                tmux_session_name = %tmux_session_name,
                rollout_path = %rollout_path.display(),
                "codex idle rollout relay skipped missing rollout path"
            );
            continue;
        }
        candidates.push(CodexResolvedSource {
            tmux_session_name,
            channel_id,
            binding,
            rollout_path,
            scan_legacy_inputs: !crate::services::tui_o::turn_mode::transcript_turns(
                channel_id.get(),
            ),
        });
    }
    candidates
}
