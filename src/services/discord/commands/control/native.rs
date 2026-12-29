#[cfg(all(any(test, feature = "test-support"), unix))]
tokio::task_local! {
    pub static AFTER_CLEAR_CAPTURE: std::cell::Cell<Option<futures::future::BoxFuture<'static, ()>>>;
}
#[cfg(unix)]
pub mod settlement;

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
}
