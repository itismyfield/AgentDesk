//! In-memory session and pending-reset state cleared when a user ends a session.

use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::super::super::SharedData;

/// The cleared channel's in-memory provider session, history, uploads and role override.
pub(super) async fn clear_session_memory(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) {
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
    shared.dispatch.role_overrides.remove(&channel_id);
}

/// A process reset applies the pending fast-mode, goals and model resets and relaunches, so their
/// markers go.
pub(super) async fn clear_process_reset_pending(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) {
    super::super::config::clear_fast_mode_reset_pending_for_channel(shared, channel_id);
    super::super::config::clear_codex_goals_reset_pending_for_channel(shared, channel_id);
    let overrides = &shared.overrides;
    overrides.model_session_reset_pending.remove(&channel_id);
    overrides.session_reset_pending.remove(&channel_id);
    super::clear_all_fast_mode_reset_markers(shared, channel_id).await;
    super::persist_codex_goals_reset_marker(shared, channel_id, false).await;
    super::release_relaunch_pending(shared, channel_id).await;
    super::relaunch::forget(channel_id);
}

#[cfg(unix)]
pub(super) mod settlement;

#[cfg(unix)]
pub(crate) fn clear_ports() -> adk_discord::services::discord::shared_state::NativeClearPorts {
    use adk_discord::services::discord::shared_state::NativeClearPorts;
    NativeClearPorts {
        resume: |shared, channel| {
            Box::pin(async move {
                let _ = settlement::route_clear(
                    shared,
                    &shared.provider,
                    channel,
                    true,
                    (None, None, None),
                    &mut None,
                    CLEAR_ACTIONS,
                )
                .await;
            })
        },
        commit_host: |shared, channel, owner, request, result| {
            Box::pin(settlement::commit_verified_clear_host(
                shared,
                channel,
                owner,
                request,
                result,
                CLEAR_ACTIONS.apply_memory,
            ))
        },
    }
}

#[cfg(unix)]
pub(super) const CLEAR_ACTIONS: settlement::ClearActions = settlement::ClearActions {
    apply_memory: |shared, channel, discarded, superseded| {
        Box::pin(async move {
            if !superseded {
                clear_session_memory(shared, channel).await;
                clear_process_reset_pending(shared, channel).await;
            }
            super::discard_native_cleared(shared, channel, discarded);
        })
    },
    herdr_hosted: super::native_clear_is_herdr,
    retire: |shared, pool, host| {
        use adk_discord::services::discord::herdr_terminate::{
            OperatorTerminate, TerminationResult, terminate_explicit_herdr,
        };
        Box::pin(async move {
            let request = OperatorTerminate {
                session_key: host.locator,
                execution_nonce: host.execution.execution_nonce,
            }
            .after_retire(|_| async { TerminationResult::Retired })
            .for_clear();
            match terminate_explicit_herdr(request, shared.clone(), pool).await {
                TerminationResult::Retired => Ok(()),
                result => Err(result.outcome().1),
            }
        })
    },
};
