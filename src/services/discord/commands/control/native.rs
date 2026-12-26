use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::super::SharedData;

pub(super) async fn clear_session_memory(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) -> Result<(), String> {
    {
        let mut data = shared.core.lock().await;
        if let Some(session) = data.sessions.get_mut(&channel_id) {
            super::super::super::settings::cleanup_channel_uploads(channel_id);
            session.clear_provider_session();
            session.history.clear();
            session.pending_uploads.clear();
            session.cleared = true;
        }
    }
    super::super::config::clear_fast_mode_reset_pending_for_channel(shared, channel_id);
    let overrides = &shared.overrides;
    overrides.model_session_reset_pending.remove(&channel_id);
    overrides.session_reset_pending.remove(&channel_id);
    super::clear_all_fast_mode_reset_markers(shared, channel_id).await;
    super::release_relaunch_pending(shared, channel_id).await;
    #[cfg(unix)]
    if let Some(pool) = &shared.pg_pool {
        use crate::services::session_host::terminal_switch::forget_conversation;
        return forget_conversation(pool, channel_id.get()).await;
    }
    Ok(())
}

#[cfg(all(test, unix))]
tokio::task_local! {
    pub(crate) static AFTER_CLEAR_CAPTURE: std::cell::Cell<Option<futures::future::BoxFuture<'static, ()>>>;
}

#[cfg(unix)]
pub(super) mod settlement;

#[cfg(unix)]
pub(crate) fn clear_ports() -> adk_discord::services::discord::shared_state::NativeClearPorts {
    use adk_discord::services::discord::shared_state::NativeClearPorts;
    use settlement::{commit_verified_clear_host, route_clear};
    NativeClearPorts {
        idle: |http, shared, ids, actor| {
            Box::pin(super::clear_idle(
                super::IdleClear(http, shared),
                ids,
                actor,
            ))
        },
        resume: |shared, channel| {
            Box::pin(async move {
                let _ = route_clear(shared, &shared.provider, channel, true, None, APPLY).await;
            })
        },
        commit_host: |shared, channel, owner, request, result| {
            Box::pin(commit_verified_clear_host(
                shared, channel, owner, request, result, APPLY,
            ))
        },
    }
}

#[cfg(unix)]
pub(super) const APPLY: settlement::ApplyMemory = |shared, channel, discarded, superseded| {
    Box::pin(async move {
        if !superseded {
            clear_session_memory(shared, channel).await?;
        }
        super::discard_native_cleared(shared, channel, discarded);
        Ok(())
    })
};
