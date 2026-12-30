use super::*;
use crate::services::chat::{adk_session, session_locator};
#[cfg(any(test, feature = "test-support"))]
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

pub struct Restore<'a> {
    pub selector_generation: Option<u64>,
    pub session_id: &'a mut Option<String>,
    pub memento_context_loaded: &'a mut bool,
    pub reason: &'a mut &'static str,
    pub cleared: bool,
    pub session_key: Option<&'a str>,
    pub tmux: Option<&'a str>,
}

pub async fn restore(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    state: Restore<'_>,
) {
    let mut state = state;
    restore_cached(shared, provider, channel_id, &mut state).await;
    if state.cleared {
        return;
    }
    #[cfg(unix)]
    if let Some(tmux) = state
        .tmux
        .filter(|_| matches!(provider, ProviderKind::Claude))
    {
        let follow =
            crate::services::chat::recovery::rotation_selector::follow_pending_rotation_selector;
        if let Some(new) = follow(shared, channel_id, tmux).await
            && state.session_id.as_deref() != Some(new.as_str())
        {
            *state.session_id = Some(new);
            *state.memento_context_loaded = false;
            *state.reason = "claude_session_rotation_followed";
        }
    }
}

pub async fn restore_cached(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    state: &mut Restore<'_>,
) {
    if state.cleared {
        *state.session_id = None;
        *state.memento_context_loaded = false;
        *state.reason = "session_cleared_by_user";
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ↻ Skipping DB provider session restore for channel {} due to prior /clear",
            channel_id.get()
        );
        return;
    }
    if state.session_id.is_some() {
        return;
    }
    let Some(key) = state.session_key else {
        *state.reason = "session_key_unavailable";
        return;
    };
    *state.reason = "no_cached_provider_session";
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        && !session_locator::can_restore(shared, provider, channel_id.get(), key).await
    {
        return;
    }
    let restored = adk_session::fetch_provider_session_id(key, provider, shared.api_port).await;
    if let Some(restored_session_id) = restored {
        *state.reason = "selector_loaded";
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            if state
                .selector_generation
                .is_some_and(|generation| generation != session.selector_generation)
            {
                *state.reason = "explicit_provider_reset";
                return;
            }
            session.restore_provider_session(Some(restored_session_id.clone()));
            *state.memento_context_loaded = session.memento_context_loaded;
        }
        *state.session_id = Some(restored_session_id);
    } else if let Some((recovered, recovered_memento_context_loaded)) =
        restore_live_tui_provider_session_from_binding(
            shared,
            channel_id,
            provider,
            state.tmux,
            Some(key),
            state.selector_generation,
        )
        .await
    {
        *state.reason = "live_tui_runtime_binding_restored";
        *state.memento_context_loaded = recovered_memento_context_loaded;
        *state.session_id = Some(recovered);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn selected_reply(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    context: RetryPromptContext,
) -> (RetryPromptContext, Option<String>) {
    let prepared = super::retry_prompt::prepare(shared, provider, channel, context).await;
    (prepared.context, prepared.rendered)
}
