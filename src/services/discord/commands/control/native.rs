#[cfg(all(any(test, feature = "test-support"), unix))]
tokio::task_local! {
    pub static AFTER_CLEAR_CAPTURE: std::cell::Cell<Option<futures::future::BoxFuture<'static, ()>>>;
}
#[cfg(unix)]
pub mod settlement;

#[cfg(unix)]
pub(super) use memory::APPLY;
pub(super) use memory::clear_session_memory;
mod memory {
    use std::sync::Arc;

    use crate::services::discord::SharedData;

    pub(in crate::services::discord::commands::control) async fn clear_session_memory(
        shared: &Arc<SharedData>,
        channel_id: crate::domain::ids::ChannelId,
    ) -> Result<(), String> {
        {
            let mut data = shared.core.lock().await;
            if let Some(session) = data.sessions.get_mut(&channel_id) {
                crate::services::discord::settings::cleanup_channel_uploads(channel_id);
                session.clear_provider_session();
                session.history.clear();
                session.pending_uploads.clear();
                session.cleared = true;
            }
        }
        {
            let mut settings = shared.settings.write().await;
            shared
                .overrides
                .model_session_reset_pending
                .remove(&channel_id);
            super::super::consume_saved_settings(
                shared,
                &mut settings,
                Some(channel_id),
                None,
                Some(channel_id),
            );
        }
        #[cfg(unix)]
        if let Some(pool) = &shared.pg_pool {
            use crate::services::session_host::terminal_switch::forget_conversation;
            return forget_conversation(pool, channel_id.get()).await;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub(in crate::services::discord::commands::control) const APPLY:
        super::settlement::ApplyMemory = |shared, channel, discarded, superseded| {
        Box::pin(async move {
            if !superseded {
                clear_session_memory(shared, channel).await?;
            }
            discard_native_cleared(shared, channel, discarded);
            Ok(())
        })
    };

    #[cfg(unix)]
    fn discard_native_cleared(
        shared: &SharedData,
        channel: crate::domain::ids::ChannelId,
        discarded: std::collections::BTreeSet<u64>,
    ) {
        crate::services::discord::catch_up::scan_progress::discard_cleared_backlog(
            shared,
            &crate::services::provider::ProviderKind::Claude,
            channel,
            discarded.into_iter(),
        );
    }
}
#[cfg(unix)]
pub fn clear_ports() -> crate::services::discord::shared_state::NativeClearPorts {
    use crate::services::discord::shared_state::NativeClearPorts;
    use settlement::{commit_verified_clear_host, route_clear};
    NativeClearPorts {
        idle: |shared, ids, actor| Box::pin(super::clear_idle(shared, ids, actor)),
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
