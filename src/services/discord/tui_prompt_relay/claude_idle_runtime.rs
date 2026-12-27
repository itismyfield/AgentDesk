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
