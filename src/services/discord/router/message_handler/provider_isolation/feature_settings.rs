use super::*;
use crate::services::discord::commands::ProviderSettingsExt;

pub(in crate::services::discord::router::message_handler) fn native_fast_mode_override_for_turn(
    provider: &ProviderKind,
    channel_fast_mode_setting: Option<bool>,
) -> Option<bool> {
    if matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        channel_fast_mode_setting
    } else {
        None
    }
}

pub(in crate::services::discord::router::message_handler) fn codex_goals_override_for_turn(
    provider: &ProviderKind,
    channel_codex_goals_setting: Option<bool>,
) -> Option<bool> {
    if matches!(provider, ProviderKind::Codex) {
        channel_codex_goals_setting
    } else {
        None
    }
}
pub(in crate::services::discord::router::message_handler) async fn feature_key(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    thread_parent: Option<&(ChannelId, Option<String>)>,
) -> ChannelId {
    shared
        .feature_settings_channel_id(
            provider,
            channel_id,
            thread_parent.map(|(parent, _)| *parent),
        )
        .await
}
