use super::*;

pub(super) async fn models_for_turn(
    shared: &Arc<SharedData>,
    (channel, binding): (ChannelId, Option<&settings::RoleBinding>),
    provider: &ProviderKind,
) -> (Option<String>, Option<String>, Option<String>) {
    use crate::services::discord::commands::{channel_effort_level, turn_launch_settings};
    let launch = turn_launch_settings(shared, channel, binding).await;
    let model = launch.model_for_turn(provider);
    let effort = channel_effort_level(launch, provider, model.as_deref()).await;
    (model.clone(), model, effort)
}

pub(super) fn headless_tmux_session_name(
    provider: &ProviderKind,
    channel: Option<&str>,
) -> Option<String> {
    if !provider.supports_tui_hosting() {
        return None;
    }
    channel.map(|name| provider.build_tmux_session_name(name))
}
