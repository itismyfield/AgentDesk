//! Session restore keeps the original policy and side-effect order.
use super::*;
#[cfg(any(test, feature = "test-support"))]
use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

crate::router_upper_measure_visibility! { [], pub(in crate::services::discord), struct Restore<'a> {
    pub session_id: &'a mut Option<String>,
    pub memento_context_loaded: &'a mut bool,
    pub reason: &'a mut &'static str,
    pub force_fresh: bool,
    pub cleared: bool,
    pub reset: bool,
    pub recreate: bool,
    pub session_key: Option<&'a str>,
    pub tmux: Option<&'a str>,
}
}

crate::router_upper_measure_visibility! { [], pub(in crate::services::discord), async fn restore(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    state: Restore<'_>,
) {
    if state.session_id.is_none() {
        if state.force_fresh {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Skipping DB provider session restore for channel {} due to /goal fresh session request",
                channel_id.get()
            );
        } else if state.cleared {
            *state.reason = "session_cleared_by_user";
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Skipping DB provider session restore for channel {} due to prior /clear",
                channel_id.get()
            );
        } else if state.reset || state.recreate {
            *state.reason = dispatch_reset_lifecycle_code(state.reset, state.recreate);
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(
                "  [{ts}] ↻ Skipping DB provider session restore for dispatch reset_provider_state={} recreate_tmux={}",
                state.reset,
                state.recreate
            );
        } else if let Some(key) = state.session_key {
            let restored = super::super::super::super::adk_session::fetch_provider_session_id(
                key,
                provider,
                shared.api_port,
            )
            .await;
            if let Some(restored_session_id) = restored {
                *state.reason = "db_provider_session_restored";
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] ↻ Restored provider session_id from DB for {}",
                    key
                );
                let mut data = shared.core.lock().await;
                if let Some(session) = data.sessions.get_mut(&channel_id) {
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
                )
                .await
            {
                *state.reason = "live_tui_runtime_binding_restored";
                *state.memento_context_loaded = recovered_memento_context_loaded;
                *state.session_id = Some(recovered);
            } else {
                *state.reason = "no_cached_provider_session";
                *state.session_id = None;
            }
        } else {
            *state.reason = "session_key_unavailable";
        }
    }
    // A pane rotation whose settle pass has not run yet still decides the session this turn resumes.
    #[cfg(unix)]
    if let Some(tmux) = state
        .tmux
        .filter(|_| matches!(provider, ProviderKind::Claude))
    {
        let follow = super::super::super::super::tui_prompt_relay::follow_pending_rotation_selector;
        if let Some(new) = follow(shared, channel_id, tmux).await
            && state.session_id.as_deref() != Some(new.as_str())
        {
            *state.session_id = Some(new);
            *state.memento_context_loaded = false;
            *state.reason = "claude_session_rotation_followed";
        }
    }
    let selected = super::super::unverified_thread_resume::Selected {
        session_id: state.session_id,
        memento_context_loaded: state.memento_context_loaded,
        reason: state.reason,
    };
    let target = (state.tmux, state.session_key);
    super::super::unverified_thread_resume::apply(shared, provider, channel_id, target, selected)
        .await;
}
}

#[cfg(test)]
#[path = "session_preparation/restore_tests.rs"]
mod tests;

crate::router_upper_measure_visibility! { [
#[cfg(any(test, feature = "test-support"))]
], pub(in crate::services::discord), async fn selected_reply(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    context: RetryPromptContext,
) -> (RetryPromptContext, Option<String>) {
    let prepared = super::retry_prompt::prepare(shared, provider, channel, context).await;
    (prepared.context, prepared.rendered)
}
}
