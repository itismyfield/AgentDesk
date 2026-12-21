//! Source discovery runs even when Legacy body delivery cannot run.
use super::super::host_defer_gate::with_mirror_timeout_summary;
use super::*;
use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;

#[cfg(all(test, unix))]
#[path = "restore_after_rehydration_tests.rs"]
mod restore_after_rehydration_tests;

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

async fn observe_hosted_promote_releases(shared: &Arc<SharedData>) {
    let Some(registry) = shared.health_registry() else {
        super::super::queue_dispatch::observe_hosted_promote_releases(shared).await;
        return;
    };
    let mut runtimes = registry.all_shared_for_provider(&shared.provider).await;
    if !runtimes.iter().any(|runtime| Arc::ptr_eq(runtime, shared)) {
        runtimes.push(shared.clone());
    }
    for runtime in runtimes {
        super::super::queue_dispatch::observe_hosted_promote_releases(&runtime).await;
    }
}

pub(super) async fn claude_rehydrate_source_phase(
    shared: &Arc<SharedData>,
    next_rehydrate: &mut tokio::time::Instant,
) {
    let now = tokio::time::Instant::now();
    if now >= *next_rehydrate {
        // Pane probes block; keep the existing pass on the blocking pool.
        let shared_for_rehydrate = shared.clone();
        let rehydrate_result = tokio::task::spawn_blocking(move || {
            with_mirror_timeout_summary(&ProviderKind::Claude, || {
                rehydrate_existing_claude_tui_bindings(&shared_for_rehydrate);
            });
        })
        .await;
        if let Err(error) = rehydrate_result {
            tracing::warn!(
                error = %error,
                "Claude TUI binding rehydrate task panicked or was cancelled"
            );
        }
        observe_hosted_promote_releases(shared).await;
        *next_rehydrate = now + CLAUDE_IDLE_REHYDRATE_POLL_INTERVAL;
    }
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
            // A verified Herdr source can exist before its watcher is attached.
            if let Some(channel) =
                crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(
                    &tmux_session_name,
                )
                .filter(|channel| crate::services::session_host::thread_host::runs_herdr(*channel))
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
            let transcript_path = transcript_path.filter(|path| {
                session_bound_discord_delivery_enabled()
                    || !super::claude_source::watcher_covers_claude_transcript(
                        shared,
                        &tmux_session_name,
                        path,
                    )
            });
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

pub(super) fn rehydrate_codex_source_bindings(shared: &Arc<SharedData>) {
    crate::services::tui_prompt_dedupe::resolve_codex_claims();
    with_mirror_timeout_summary(&ProviderKind::Codex, || {
        rehydrate_existing_codex_tui_bindings(shared);
    });
}

/// A source bound after the boot scan wakes its channel's existing input owner once
/// per exact source; it never re-attaches a legacy watcher.
async fn wake_exact_codex_owners(shared: &Arc<SharedData>) {
    static WOKEN: Mutex<std::collections::BTreeSet<(u64, String, String)>> =
        Mutex::new(std::collections::BTreeSet::new());
    use crate::services::discord::turn_presence::activity::unbound::exact_bound::codex_wake_source;
    for (tmux, _) in
        crate::services::tui_prompt_dedupe::runtime_bindings_for_kind(RuntimeHandoffKind::CodexTui)
    {
        let Some(channel) =
            crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(&tmux)
        else {
            continue;
        };
        let channel_id = ChannelId::new(channel);
        if shared.tmux_watchers.channel_binding(&channel_id).is_some() {
            continue;
        }
        let Some(output_path) = codex_wake_source(shared, channel_id, &tmux).await else {
            continue;
        };
        if !WOKEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((channel, tmux, output_path))
        {
            continue;
        }
        crate::services::discord::schedule_deferred_idle_queue_kickoff(
            shared.clone(),
            ProviderKind::Codex,
            channel_id,
            "codex_exact_source_bound",
        );
    }
}

pub(super) async fn codex_source_phase(
    shared: &Arc<SharedData>,
    next_rehydrate: &mut tokio::time::Instant,
) -> Vec<CodexResolvedSource> {
    let now = tokio::time::Instant::now();
    if now >= *next_rehydrate {
        let shared_for_rehydrate = shared.clone();
        let completed = super::codex_idle_rollout::codex_discovery_pass(move || {
            rehydrate_codex_source_bindings(&shared_for_rehydrate);
        })
        .await;
        if completed {
            wake_exact_codex_owners(shared).await;
        }
        observe_hosted_promote_releases(shared).await;
        *next_rehydrate = now + CLAUDE_IDLE_REHYDRATE_POLL_INTERVAL;
    }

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
