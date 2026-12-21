use super::*;

pub(super) const VERIFIED_CODEX_RESET_REFUSAL: &str =
    "검증된 Codex 실행은 출력 처리가 확정될 때까지 초기화할 수 없어요. 세션과 대기열을 유지했어요";

pub(in crate::services::discord) async fn verified_codex_reset_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) -> Option<&'static str> {
    verified_codex_reset_refusal_for_target(shared, provider, channel_id, None).await
}

pub(in crate::services::discord) async fn verified_codex_reset_refusal_for_target(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    approved_tmux: Option<&str>,
) -> Option<&'static str> {
    #[cfg(unix)]
    if matches!(provider, ProviderKind::Codex) {
        let tmux = {
            let data = shared.core.lock().await;
            data.sessions
                .get(&channel_id)
                .and_then(|session| session.channel_name.as_deref())
                .map(|name| provider.build_tmux_session_name(name))
        };
        let tmux = approved_tmux.or(tmux.as_deref());
        let canary = crate::services::codex_tui::canary::CANARY_TMUX;
        let canary_channel = crate::services::codex_tui::canary::CANARY_CHANNEL;
        // Hold the exact trial target before its in-progress launch can publish a pin.
        if channel_id.get() == canary_channel
            && crate::services::codex_tui::canary::enabled_for(canary)
            && (tmux == Some(canary)
                || (tmux.is_none()
                    && crate::services::discord::tui_prompt_relay::resolve_known_tmux_channel_id(
                        shared, canary,
                    ) == Some(canary_channel)))
        {
            return Some(VERIFIED_CODEX_RESET_REFUSAL);
        }
        // A lost session row cannot erase the incarnation's pinned source evidence.
        if tmux.is_some_and(crate::services::tui_prompt_dedupe::codex_verified_requires_proof)
            || crate::services::tui_prompt_dedupe::codex_verified_channel_requires_proof(
                channel_id.get(),
            )
        {
            return Some(VERIFIED_CODEX_RESET_REFUSAL);
        }
    }
    #[cfg(not(unix))]
    let _ = (shared, provider, channel_id, approved_tmux);
    None
}

pub(in crate::services::discord) fn reset_managed_process_session(session_name: &str) -> bool {
    #[cfg(unix)]
    if crate::services::tui_prompt_dedupe::codex_verified_requires_proof(session_name) {
        return false;
    }
    end_managed_process_session(session_name).unwrap_or(false)
}

pub(super) fn end_managed_process_session(session_name: &str) -> Result<bool, ()> {
    #[cfg(unix)]
    let _fence =
        crate::services::tmux_common::runtime_hint_fence::RuntimeHintFence::acquire(session_name)
            .map_err(|_| ())?;
    Ok(end_process(session_name))
}

pub(super) fn end_process(session_name: &str) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(handle) = crate::services::session_backend::remove_process_session(session_name) {
        crate::services::session_backend::terminate_process_handle(handle);
        return true;
    }
    let _ = session_name;
    false
}
