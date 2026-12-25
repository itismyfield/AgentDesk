use super::super::super::prompt_builder::{ChannelContext, build_system_prompt_with_manifest};
use super::super::super::{DispatchProfile, PromptProfiles, settings};
use super::*;
use poise::serenity_prelude::ChannelId;

pub(super) struct PromptBinding {
    pub(super) role: Option<settings::RoleBinding>,
    pub(super) profile: DispatchProfile,
    pub(super) workspace: Option<String>,
    memory_channel: ChannelId,
}

pub(super) fn prompt_binding(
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

pub(super) async fn build(
    ctx: Context<'_>,
    provider: &ProviderKind,
    session_id: &str,
) -> Result<(String, usize), Error> {
    let shared = &ctx.data().shared;
    let channel = ctx.channel_id();
    let (name, category) = {
        let core = shared.core.lock().await;
        let session = core.sessions.get(&channel);
        (
            session.and_then(|s| s.channel_name.clone()),
            session.and_then(|s| s.category_name.clone()),
        )
    };
    let is_dm = ctx.guild_id().is_none();
    let parent = if is_dm {
        None
    } else {
        super::super::super::resolve_thread_parent(&ctx.serenity_context().http, channel).await
    };
    let is_thread = parent.is_some();
    let role_channel = shared
        .dispatch
        .role_overrides
        .get(&channel)
        .map(|c| *c)
        .unwrap_or(channel);
    let PromptBinding {
        role,
        profile,
        workspace,
        memory_channel,
    } = prompt_binding(role_channel, name.as_deref(), parent.as_ref());
    let path = super::super::current_working_dir(shared, channel)
        .await
        .or(workspace)
        .ok_or("현재 세션의 작업 디렉터리가 없어요.")?;
    let memory = settings::memory_settings_for_binding(role.as_ref());
    let shared_knowledge =
        if profile == DispatchProfile::Full && matches!(provider, ProviderKind::Claude) {
            super::super::super::shared_memory::load_shared_knowledge()
        } else {
            None
        };
    let context = ChannelContext::new(
        name.as_deref(),
        category.as_deref(),
        provider,
        is_dm,
        is_thread,
    );
    let built = build_system_prompt_with_manifest(
        context,
        &shared.channel_roster(channel, ctx.author().id, &ctx.author().name),
        &path,
        channel,
        memory_channel,
        &ctx.data().token,
        role.as_ref(),
        PromptProfiles::inspection(profile)
            .in_thread(shared.pg_pool.as_ref(), is_thread.then_some(channel))
            .await,
        shared_knowledge.as_deref(),
        None,
        Some(&memory),
        crate::services::mcp_config::provider_has_memento_mcp(provider),
        matches!(provider, ProviderKind::Claude),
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
    let prompt = if matches!(provider, ProviderKind::Codex) {
        crate::services::codex::compose_codex_developer_instructions(
            Some(&built.system_prompt),
            None,
        )
        .unwrap_or_default()
    } else {
        built.system_prompt
    };
    Ok((prompt, built.anchor_count))
}
