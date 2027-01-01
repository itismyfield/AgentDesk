use std::sync::Arc;

use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::models::launch::same_model_override;
use crate::services::chat::settings::load_last_session_path_async;

pub fn session_reset_required_for_model_change(
    provider: &ProviderKind,
    current_override: Option<&str>,
    next_override: Option<&str>,
) -> bool {
    if same_model_override(current_override, next_override) {
        return false;
    }

    if next_override.is_none() {
        return !provider.default_model_behavior().resume_without_reset;
    }

    true
}

pub async fn channel_target(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    provider: &ProviderKind,
    channel_name_hint: Option<String>,
) -> (ProviderKind, Option<String>) {
    let session_channel_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.channel_name.clone())
    };
    let channel_name = session_channel_name.or(channel_name_hint);
    (provider.clone(), channel_name)
}

pub fn session_toggle_reset_line(reset_pending: bool, next: &str) -> String {
    use super::channel_settings::RESET;
    use super::channel_settings::notices::KEEP_CHAT;
    if reset_pending {
        RESET.into()
    } else {
        format!("{next} {KEEP_CHAT}")
    }
}

pub async fn current_working_dir(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
) -> Option<String> {
    let deadline = crate::utils::bridge_deadline::current();
    if let Some(path) = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|session| session.current_path.clone())
    } {
        return Some(path);
    }

    load_last_session_path_async(
        shared.pg_pool.as_ref(),
        &shared.token_hash,
        channel_id.get(),
        deadline,
    )
    .await
}
