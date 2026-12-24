use super::*;

#[cfg(unix)]
pub(in crate::services::discord) fn spawn_claude_idle_transcript_relay(shared: Arc<SharedData>) {
    super::super::subagent_card::start_observing();
    super::super::task_supervisor::spawn_observed(
        "claude_idle_transcript_relay",
        async move {
            let mut next_rehydrate = tokio::time::Instant::now();
            loop {
                super::source_tick::claude_rehydrate_source_phase(&shared, &mut next_rehydrate)
                    .await;
                settle_claude_session_rotations(&shared).await;
                super::source_tick::claude_source_phase(&shared).await;

                tokio::time::sleep(CODEX_IDLE_ROLLOUT_POLL_INTERVAL).await;
            }
        }
        .instrument(tracing::info_span!(
            "claude_idle_transcript_relay",
            provider = ProviderKind::Claude.as_str(),
            runtime_kind = RuntimeHandoffKind::ClaudeTui.as_str(),
        )),
    );
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn plain_tmux_names_cannot_claim_a_rehydrated_claude_channel() {
        assert_eq!(
            ["adk-cc", "adk-cc-2"].map(|name| {
                rehydrated_channel_id_for_segment(&ProviderKind::Claude, name, "adk-cc", 42)
            }),
            [None, None]
        );
    }

    #[test]
    fn rehydration_compares_the_parent_segment_of_prefixed_sessions() {
        let provider = ProviderKind::Claude;
        let parent = "adk-cc";
        let source = provider.build_tmux_session_name("adk-cc-t1504559172420000000");
        assert_eq!(
            rehydrated_channel_id_for_segment(&provider, &source, parent, 42),
            Some(1504559172420000000)
        );
        let source = provider.build_tmux_session_name("adk-cc-1504559172420000000");
        assert_eq!(
            rehydrated_channel_id_for_segment(&provider, &source, parent, 42),
            None
        );
    }
}

#[cfg(unix)]
pub(in crate::services::discord) fn resolve_rehydrated_claude_tmux_channel_id(
    tmux_session_name: &str,
) -> Option<u64> {
    resolve_rehydrated_tmux_channel_id(&ProviderKind::Claude, tmux_session_name)
}

/// Attribute panes using existing durable, watcher, configured-name and runtime views.
/// This observes ownership for census and reset guards without publishing a binding.
#[cfg(unix)]
pub(in crate::services::discord) fn resolve_known_tmux_channel_id(
    tmux_session_name: &str,
) -> Option<u64> {
    let durable = crate::services::tmux_common::read_tmux_channel_binding(tmux_session_name);
    durable
        .or_else(|| {
            let provider = crate::services::provider::session_source::tmux_session_provider(
                tmux_session_name,
            )?;
            resolve_rehydrated_tmux_channel_id(&provider, tmux_session_name)
        })
        .or_else(|| {
            crate::services::tui_prompt_dedupe::owner_channel_for_tmux_session(tmux_session_name)
        })
        .filter(|channel| *channel != 0)
}

#[cfg(unix)]
pub(super) fn resolve_rehydrated_tmux_channel_id(
    provider: &ProviderKind,
    tmux_session_name: &str,
) -> Option<u64> {
    let mut matched: Option<u64> = None;
    for binding in super::super::settings::list_registered_channel_bindings() {
        if &binding.owner_provider != provider {
            continue;
        }
        let channel_id_text = binding.channel_id.to_string();
        let mut segments = vec![channel_id_text.as_str()];
        if let Some(fallback_name) = binding
            .fallback_name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            segments.push(fallback_name);
        }
        for segment in segments {
            let Some(candidate_channel_id) = rehydrated_channel_id_for_segment(
                provider,
                tmux_session_name,
                segment,
                binding.channel_id,
            ) else {
                continue;
            };
            if matched.is_some_and(|existing| existing != candidate_channel_id) {
                tracing::warn!(
                    tmux_session_name,
                    provider = provider.as_str(),
                    channel_id = candidate_channel_id,
                    existing_channel_id = matched.unwrap_or_default(),
                    "TUI rehydrate skipped ambiguous exact session-name match"
                );
                return None;
            }
            matched = Some(candidate_channel_id);
        }
    }
    matched
}

#[cfg(unix)]
pub(super) fn rehydrated_channel_id_for_segment(
    provider: &ProviderKind,
    tmux_session_name: &str,
    segment: &str,
    parent_channel_id: u64,
) -> Option<u64> {
    let base = provider.build_tmux_session_name(segment);
    if base == tmux_session_name {
        return Some(parent_channel_id);
    }
    let (parent, id) = crate::domain::provider::naming::legacy_thread_parts(tmux_session_name)?;
    if parent != base {
        return None;
    }
    id.parse().ok()
}

#[cfg(unix)]
pub(super) fn claude_tui_rehydrate_start_offset(transcript_path: &Path) -> u64 {
    std::fs::metadata(transcript_path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}
