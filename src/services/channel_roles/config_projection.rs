use dashmap::DashMap;
use poise::serenity_prelude::ChannelType::{NewsThread, PrivateThread, PublicThread, Unknown};
use poise::serenity_prelude::{ChannelId, GuildChannel};
use std::collections::HashSet;
use std::sync::LazyLock;

use super::{RoleProjection, resolve_agent_memory_settings, resolve_memory_settings};
use crate::config::{AgentChannelConfig, Config};
use crate::services::org_catalog::{
    AgentDef, ChannelBinding, OrgSchema, configured_auth_profile, provider_primary_profile,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::surface_policy::{Relation, VerifiedSurface, relation};
pub use crate::services::session_host::surface_policy::{
    known_thread_parent, remember_thread_parent,
};
use crate::utils::format::expand_tilde_string as expand_tilde;

pub fn default_prompt_path(role_id: &str) -> Option<String> {
    let root = crate::config::runtime_root()?;
    let agents_root = crate::runtime_layout::managed_agents_root(&root);
    let canonical = agents_root.join(role_id).join("IDENTITY.md");
    if canonical.exists() {
        return Some(canonical.display().to_string());
    }
    let legacy_flat = agents_root.join(format!("{role_id}.prompt.md"));
    if legacy_flat.exists() {
        return Some(legacy_flat.display().to_string());
    }
    Some(canonical.display().to_string())
}

pub fn default_workspace(role_id: &str) -> Option<String> {
    let root = crate::config::runtime_root()?;
    Some(root.join("workspaces").join(role_id).display().to_string())
}

pub fn configured_workspaces() -> Vec<String> {
    let Some(config) = crate::config::runtime_config_optional() else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut workspaces = Vec::new();
    for agent in &config.agents {
        for (_provider_key, channel) in agent.channels.iter() {
            let Some(workspace) = channel
                .workspace()
                .map(|value| expand_tilde(&value))
                .or_else(|| default_workspace(&agent.id))
            else {
                continue;
            };
            if seen.insert(workspace.clone()) {
                workspaces.push(workspace);
            }
        }
    }
    workspaces
}

fn match_channel(
    channel: &AgentChannelConfig,
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<u8> {
    let channel_id_str = channel_id.get().to_string();
    if let Some(explicit_channel_id) = channel.channel_id() {
        return (explicit_channel_id == channel_id_str).then_some(2);
    }

    let channel_name = channel_name?.trim();
    if channel_name.is_empty() {
        return None;
    }
    channel
        .aliases()
        .iter()
        .any(|alias| alias == channel_name)
        .then_some(1)
}

pub fn find_channel_binding<'a>(
    config: &'a Config,
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<(
    &'a crate::config::AgentDef,
    &'static str,
    &'a AgentChannelConfig,
)> {
    let mut best: Option<(
        &crate::config::AgentDef,
        &'static str,
        &AgentChannelConfig,
        u8,
    )> = None;

    for agent in &config.agents {
        for (provider_key, channel) in agent.channels.iter() {
            let Some(provider_key) = crate::services::provider::intern_provider_id(provider_key)
                .or_else(|| crate::domain::provider::retired_provider_id(provider_key))
            else {
                continue;
            };
            let Some(score) = match_channel(channel, channel_id, channel_name) else {
                continue;
            };

            if best
                .as_ref()
                .map(|(_, _, _, best_score)| score > *best_score)
                .unwrap_or(true)
            {
                best = Some((agent, provider_key, channel, score));
            }
        }
    }

    best.map(|(agent, provider_key, channel, _)| (agent, provider_key, channel))
}

pub fn channel_a2ui_enabled(channel_id: ChannelId, channel_name: Option<&str>) -> bool {
    let Some(config) = crate::config::runtime_config_optional() else {
        return false;
    };
    find_channel_binding(&config, channel_id, channel_name)
        .is_some_and(|(_, _, channel)| channel.a2ui_enabled)
}

static CHANNEL_NAMES: LazyLock<DashMap<u64, String>> = LazyLock::new(Default::default);

pub fn remember_channel_name(channel: ChannelId, name: &str) {
    CHANNEL_NAMES.insert(channel.get(), name.into());
}

pub fn inherited_settings_parent(channel: ChannelId) -> Option<(ChannelId, Option<String>)> {
    let parent = known_thread_parent(channel).or_else(|| match relation(channel.get()) {
        Relation::Child { parent } => Some(parent),
        _ => None,
    })?;
    let name = CHANNEL_NAMES.get(&parent).map(|name| name.clone());
    let parent = ChannelId::new(parent);
    thread_inheritance_enabled(parent, name.as_deref()).then_some((parent, name))
}

pub fn thread_inheritance_enabled(channel_id: ChannelId, channel_name: Option<&str>) -> bool {
    crate::config::snapshot()
        .or_else(|| crate::config::runtime_config_optional().map(std::sync::Arc::new))
        .is_none_or(|config| {
            find_channel_binding(&config, channel_id, channel_name)
                .is_none_or(|(_, _, channel)| channel.thread_inherit)
        })
}

pub fn remember_channel_identity(channel: &GuildChannel) {
    if let Some(parent) = VerifiedSurface::checked_parent(channel) {
        remember_thread_parent(channel.id, ChannelId::new(parent));
    } else if !matches!(
        channel.kind,
        PublicThread | PrivateThread | NewsThread | Unknown(_)
    ) {
        remember_channel_name(channel.id, &channel.name);
    }
}

pub fn known_channel_name(channel_id: u64) -> Option<String> {
    let known = CHANNEL_IDENTITIES.get(&channel_id);
    known.and_then(|known| known.name.clone()).or_else(|| {
        let config = crate::config::runtime_config_optional()?;
        let (_, _, channel) = find_channel_binding(&config, ChannelId::new(channel_id), None)?;
        channel.channel_name()
    })
}

pub fn channel_link_previews_enabled(channel_id: ChannelId) -> bool {
    let Some(config) = crate::config::snapshot()
        .or_else(|| crate::config::runtime_config_optional().map(std::sync::Arc::new))
        .filter(|config| config.agents.iter().any(|agent| agent.link_previews))
    else {
        return false;
    };
    let known_parent = known_thread_parent(channel_id);
    let logical = match relation(channel_id.get()) {
        Relation::Child { parent } if known_parent.is_none_or(|known| known == parent) => parent,
        Relation::NotChild => known_parent.unwrap_or(channel_id.get()),
        _ => return false,
    };
    let name = CHANNEL_NAMES.get(&logical);
    find_channel_binding(
        &config,
        ChannelId::new(logical),
        name.as_ref().map(|name| name.as_str()),
    )
    .is_some_and(|(agent, _, _)| agent.link_previews)
}

pub fn binding_provider(
    _agent: &crate::config::AgentDef,
    provider_key: &str,
    channel: &AgentChannelConfig,
) -> Option<ProviderKind> {
    channel
        .provider()
        .or_else(|| Some(provider_key.to_string()))
        .and_then(|raw| ProviderKind::from_str_or_retired(&raw))
}

pub fn role_projection_from_channel(
    agent: &crate::config::AgentDef,
    provider_key: &str,
    channel: &AgentChannelConfig,
) -> RoleProjection {
    RoleProjection {
        role_id: agent.id.clone(),
        prompt_file: channel
            .prompt_file()
            .map(|value| expand_tilde(&value))
            .or_else(|| default_prompt_path(&agent.id))
            .unwrap_or_default(),
        provider: binding_provider(agent, provider_key, channel),
        model: channel.model(),
        reasoning_effort: channel.reasoning_effort(),
        peer_agents_enabled: channel.peer_agents().unwrap_or(true),
        auth_profile: "default".to_string(),
        memory: resolve_agent_memory_settings(Some(agent)),
    }
}

pub(crate) fn config_role_binding(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<RoleProjection> {
    let config = crate::config::runtime_config_optional()?;
    let (agent, provider_key, channel) = find_channel_binding(&config, channel_id, channel_name)?;
    Some(role_projection_from_channel(agent, provider_key, channel))
}

pub(crate) fn config_workspace(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<String> {
    let config = crate::config::runtime_config_optional()?;
    let (agent, _provider_key, channel) = find_channel_binding(&config, channel_id, channel_name)?;
    channel
        .workspace()
        .map(|value| expand_tilde(&value))
        .or_else(|| default_workspace(&agent.id))
}

/// Resolve a channel binding from org schema, returning the ChannelBinding
/// and the agent definition it refers to.
fn resolve_channel_binding<'a>(
    schema: &'a OrgSchema,
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<(&'a ChannelBinding, &'a AgentDef)> {
    let channels = schema.channels.as_ref()?;

    // 1. Try by_id
    if let Some(by_id) = &channels.by_id {
        let key = channel_id.get().to_string();
        if let Some(binding) = by_id.get(&key) {
            if let Some(agent_def) = schema.agents.get(&binding.agent) {
                return Some((binding, agent_def));
            }
        }
    }

    // 2. Try by_name (if enabled)
    if let Some(by_name) = &channels.by_name {
        let enabled = by_name.enabled.unwrap_or(false);
        if enabled {
            if let (Some(mappings), Some(cname)) = (&by_name.mappings, channel_name) {
                if let Some(binding) = mappings.get(cname) {
                    if let Some(agent_def) = schema.agents.get(&binding.agent) {
                        return Some((binding, agent_def));
                    }
                }
            }
        }
    }

    None
}

pub(crate) fn org_role_binding(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<RoleProjection> {
    let schema = super::load_org_document()?;
    let (ch_binding, agent_def) = resolve_channel_binding(&schema, channel_id, channel_name)?;

    // Channel-level overrides take priority over agent-level defaults
    let provider = ch_binding
        .provider
        .as_deref()
        .or(agent_def.provider.as_deref())
        .and_then(ProviderKind::from_str_or_retired);

    let model = ch_binding.model.clone().or_else(|| agent_def.model.clone());
    let peer_agents_enabled = ch_binding
        .peer_agents
        .or(agent_def.peer_agents)
        .unwrap_or(true);
    let memory = resolve_memory_settings(agent_def.memory.as_ref(), ch_binding.memory.as_ref());

    // Explicit prompt_file > auto-derived from prompts_root > empty
    let prompt_file = agent_def
        .prompt_file
        .as_deref()
        .map(expand_tilde)
        .or_else(|| {
            schema.prompts_root.as_deref().map(|root| {
                let base = expand_tilde(root);
                format!("{}/agents/{}/IDENTITY.md", base, ch_binding.agent)
            })
        })
        .unwrap_or_default();

    let auth_profile = configured_auth_profile(
        ch_binding.auth_profile.as_deref(),
        agent_def.auth_profile.as_deref(),
    )
    .map(str::to_string)
    .unwrap_or_else(|| {
        provider_primary_profile(
            schema.provider_auth_primary_profiles.as_ref(),
            provider.as_ref().map(ProviderKind::as_str),
        )
    });

    Some(RoleProjection {
        role_id: ch_binding.agent.clone(),
        prompt_file,
        provider,
        model,
        reasoning_effort: None,
        peer_agents_enabled,
        auth_profile,
        memory,
    })
}

pub(crate) fn org_workspace(channel_id: ChannelId, channel_name: Option<&str>) -> Option<String> {
    let schema = super::load_org_document()?;
    let (ch_binding, agent_def) = resolve_channel_binding(&schema, channel_id, channel_name)?;

    // Channel-level workspace overrides agent-level default
    let ws = ch_binding
        .workspace
        .as_deref()
        .or(agent_def.workspace.as_deref())?;

    Some(expand_tilde(ws))
}

#[cfg(test)]
mod link_previews_tests {
    use super::*;
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use crate::services::session_host::surface_policy::force_relation_for_test;

    #[test]
    fn preview_identity_and_parent_are_resolved_again_on_live_reload() {
        isolated(|| {
            let fixture = Fixture::new();
            let initial = r#"
agents:
  - id: preview
    name: Preview
    provider: claude
    channels:
      claude: {id: '2401'}
      codex: {id: '2403'}
  - id: default
    name: Default
    provider: claude
    channels:
      claude: {id: '2402'}
"#;
            let enabled = initial
                .replace("name: Preview", "name: Preview\n    link_previews: true")
                .replace("{id: '2403'}", "preview-alias");
            let disabled = enabled.replace("true", "false");
            fixture.install(initial, &enabled);
            let enabled_parent = ChannelId::new(2401);
            let disabled_parent = ChannelId::new(2402);
            let alias = ChannelId::new(2403);
            let child = ChannelId::new(2404);
            let default_child = ChannelId::new(2405);
            let unresolved = ChannelId::new(2406);
            let cold_child = ChannelId::new(2407);
            let record_name = |id: ChannelId, name: &str| {
                remember_channel_identity(
                    &serde_json::from_value(serde_json::json!({
                        "id": id.to_string(), "type": 0, "name": name,
                    }))
                    .unwrap(),
                );
            };
            record_name(alias, "preview-alias");
            for (id, parent) in [(child, alias), (default_child, disabled_parent)] {
                remember_channel_identity(&serde_json::from_value(serde_json::json!({
                    "id": id.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "preview-alias",
                })).unwrap());
            }
            let _held = force_relation_for_test(unresolved.get(), Relation::Unresolved);
            let _recovered = force_relation_for_test(
                cold_child.get(),
                Relation::Child {
                    parent: enabled_parent.get(),
                },
            );
            let assert_enabled = |expected| {
                for id in [enabled_parent, alias, child, cold_child] {
                    assert_eq!(channel_link_previews_enabled(id), expected, "channel {id}");
                }
            };
            assert_enabled(false);
            fixture.reload();
            assert_enabled(true);
            for id in [disabled_parent, default_child, unresolved] {
                assert!(!channel_link_previews_enabled(id), "channel {id}");
            }
            record_name(alias, "renamed");
            assert!(!channel_link_previews_enabled(child));
            record_name(alias, "preview-alias");
            fixture.write(&disabled);
            fixture.reload();
            assert_enabled(false);
        });
    }
}
