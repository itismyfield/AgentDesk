use super::*;

pub(super) async fn models_for_turn(
    shared: &Arc<SharedData>,
    (channel, binding): (ChannelId, Option<&settings::RoleBinding>),
    provider: &ProviderKind,
    metadata: Option<&serde_json::Value>,
) -> (Option<String>, Option<String>, Option<String>) {
    use crate::services::discord::commands::{channel_effort_level, turn_launch_settings};
    let model_channel = metadata_parent_channel_id(metadata).unwrap_or(channel);
    let launch = turn_launch_settings(shared, channel, model_channel, binding).await;
    let model = launch.model_for_turn(provider);
    let effort = channel_effort_level(launch, provider, model.as_deref()).await;
    (model.clone(), model, effort)
}

pub(super) fn headless_tmux_session_name(
    provider: &ProviderKind,
    channel: Option<&str>,
) -> Option<String> {
    if !provider.uses_managed_tmux_backend() {
        return None;
    }
    channel.map(|name| provider.build_tmux_session_name(name))
}

pub(super) fn recovery_agent(metadata: Option<&serde_json::Value>) -> Option<&str> {
    if !crate::services::agent_recovery::admission::recovery_start_active() {
        return None;
    }
    metadata?
        .get("agent_id")?
        .as_str()
        .map(str::trim)
        .filter(|agent_id| !agent_id.is_empty())
}

pub(super) fn recovery_role_binding(
    agent_id: &str,
    provider: &ProviderKind,
    channel_binding: Option<&settings::RoleBinding>,
) -> settings::RoleBinding {
    let same_agent = channel_binding.filter(|binding| binding.role_id == agent_id);
    let prompt_file = same_agent
        .filter(|binding| !binding.prompt_file.is_empty())
        .map(|binding| binding.prompt_file.clone())
        .or_else(|| {
            crate::services::channel_roles::config_projection::default_prompt_path(agent_id)
        })
        .unwrap_or_default();
    let (model, reasoning_effort) = same_agent
        .filter(|binding| binding.provider.as_ref().is_none_or(|p| p == provider))
        .map(|binding| (binding.model.clone(), binding.reasoning_effort.clone()))
        .unwrap_or_default();
    settings::RoleBinding {
        role_id: agent_id.to_string(),
        prompt_file,
        provider: Some(provider.clone()),
        model,
        reasoning_effort,
        peer_agents_enabled: true,
        memory: settings::memory_settings_for_role(agent_id),
    }
}
