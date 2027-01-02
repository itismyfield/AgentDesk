use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::{
    ProviderKind, SharedKnowledgePlacement, compose_developer_instructions,
};
use crate::services::chat::Data;
use crate::services::chat::Error;
use crate::services::chat::prompt::PromptProfiles;
use crate::services::chat::prompt::{ChannelContext, build_system_prompt_with_manifest};
use crate::services::chat::{DispatchProfile, settings};

pub struct PromptBinding {
    pub role: Option<settings::RoleBinding>,
    pub profile: DispatchProfile,
    pub workspace: Option<String>,
    memory_channel: ChannelId,
}

pub fn prompt_binding(
    channel: ChannelId,
    name: Option<&str>,
    parent: Option<&(ChannelId, Option<String>)>,
) -> PromptBinding {
    let settings = settings::SettingsChannel::under(channel, name, parent);
    let role = settings::resolve_role_binding(&settings);
    let (source, source_name) = settings.key();
    PromptBinding {
        profile: settings::resolve_dispatch_profile(&settings).unwrap_or(DispatchProfile::Full),
        workspace: settings::resolve_workspace(source, source_name),
        memory_channel: role.as_ref().map_or(channel, |_| source),
        role,
    }
}

pub async fn build(
    data: &Data,
    channel: ChannelId,
    (is_dm, parent): (bool, Option<(ChannelId, Option<String>)>),
    author: UserId,
    provider: &ProviderKind,
    session_id: &str,
) -> Result<(String, usize), Error> {
    let shared = &data.shared;
    let (name, category) = {
        let core = shared.core.lock().await;
        let session = core.sessions.get(&channel);
        (
            session.and_then(|s| s.channel_name.clone()),
            session.and_then(|s| s.category_name.clone()),
        )
    };
    let is_thread = parent.is_some();
    let PromptBinding {
        role,
        profile,
        workspace,
        memory_channel,
    } = prompt_binding(channel, name.as_deref(), parent.as_ref());
    let path = super::config_channel::current_working_dir(shared, channel)
        .await
        .or(workspace)
        .ok_or("현재 세션의 작업 폴더가 없어요.")?;
    let memory = settings::memory_settings_for_binding(role.as_ref());
    let shared_knowledge = if profile == DispatchProfile::Full
        && provider.descriptor().is_ok_and(|entry| {
            entry.shared_knowledge_placement == SharedKnowledgePlacement::SystemPrompt
        }) {
        crate::services::chat::shared_memory::load_shared_knowledge()
    } else {
        None
    };
    let context = ChannelContext::new(name.as_deref(), category.as_deref(), provider, is_dm);
    let built = build_system_prompt_with_manifest(
        context,
        is_dm.then_some(author),
        &path,
        channel,
        memory_channel,
        &data.token,
        role.as_ref(),
        PromptProfiles::inspection(profile)
            .in_thread(shared.pg_pool.as_ref(), is_thread.then_some(channel))
            .await,
        shared_knowledge.as_deref(),
        None,
        Some(&memory),
        crate::services::mcp_config::provider_has_memento_mcp(provider),
        provider
            .descriptor()
            .is_ok_and(|entry| entry.supports_deferred_tool_search),
        None,
        None,
    )
    .with_session_anchors(crate::services::memory::SessionAnchorRequest {
        settings: &memory,
        provider,
        current_path: &path,
        channel_id: channel.get(),
        memory_scope_channel_id: memory_channel.get(),
        role_id: role.as_ref().map(|binding| binding.role_id.as_str()),
        session_id: Some(session_id),
        fresh: false,
    })
    .await;
    let prompt = if let Some(suffix) = provider
        .descriptor()
        .ok()
        .and_then(|entry| entry.developer_instructions_suffix)
    {
        compose_developer_instructions(Some(&built.system_prompt), suffix).unwrap_or_default()
    } else {
        built.system_prompt
    };
    Ok((prompt, built.anchor_count))
}
