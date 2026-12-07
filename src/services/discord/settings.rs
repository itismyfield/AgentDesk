use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use serenity::ChannelId;

use poise::serenity_prelude as serenity;

#[cfg(test)]
use crate::runtime_layout;
use crate::services::agent_protocol::DEFAULT_ALLOWED_TOOLS;
use crate::services::provider::ProviderKind;

mod content;
mod memory;
mod read;
mod validation;
mod write;

use super::DiscordBotSettings;
use super::agentdesk_config;
use super::formatting::normalize_allowed_tools;
use super::org_schema;
use super::runtime_store;
use super::runtime_store::{bot_settings_path, discord_uploads_root};

use crate::domain::memory::ResolvedMemorySettings;
pub use crate::services::channel_roles::{memory_settings_for_role, resolve_agent_memory_settings};
use crate::utils::discord::discord_token_hash;
pub(super) use content::render_secretary_delegation;
pub use content::{
    channel_upload_dir, cleanup_channel_uploads, cleanup_old_uploads, load_review_tuning_guidance,
    load_role_prompt, load_shared_prompt_for_profile, read_canon_prompt,
    render_peer_agent_guidance,
};
pub(in crate::services::discord) use content::{
    load_shared_prompt_with_bindings, read_profile_prompt,
};
pub use memory::memory_settings_for_binding;
pub use read::{
    confirmed_restart_report_candidates, load_discord_bot_launch_configs,
    resolve_discord_bot_provider, resolve_discord_token_by_hash,
};
pub use read::{load_bot_settings, load_last_session_path};
pub use validation::list_registered_channel_bindings;
// #2047 Finding 5 — `resolve_role_binding` is exposed crate-wide so the HTTP
// routes layer (`src/server/routes/discord.rs`) can deny `/api/discord/channels/*`
// proxy lookups for channels that are not registered with this AgentDesk
// instance. All other validation helpers remain super-scoped.
pub use crate::services::channel_roles::resolve_workspace;
pub use validation::resolve_role_binding;
pub use validation::{
    BotChannelRoutingGuardFailure, bot_settings_allow_channel, channel_supports_provider,
    has_configured_channel_binding, resolve_cache_ttl_minutes, resolve_dispatch_profile,
    validate_bot_channel_routing, validate_bot_channel_routing_with_provider_channel,
};
pub use write::save_bot_settings;

pub fn install_dispatch_ports() {
    crate::services::dispatches::command_bot_launch::install(|| {
        load_discord_bot_launch_configs()
            .into_iter()
            .map(|launch| launch.token)
            .collect()
    });
}

fn json_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|raw| raw.parse::<u64>().ok()))
}

fn default_allowed_tools_for_provider(provider: &ProviderKind) -> Vec<String> {
    // Qwen validates `allowed_tools` against its own QWEN_SUPPORTED_ALLOWED_TOOLS list at
    // session start and errors on unknown entries. The shared DEFAULT_ALLOWED_TOOLS now
    // includes Claude-only tools (Monitor, BashOutput, KillBash, SlashCommand) that Qwen
    // does not recognize, so a Qwen bot with an omitted `allowed_tools` field would fail
    // to launch. Hand Qwen its own supported list instead.
    let source: &[&str] = match provider {
        ProviderKind::Qwen => crate::services::qwen::QWEN_SUPPORTED_ALLOWED_TOOLS,
        _ => DEFAULT_ALLOWED_TOOLS,
    };
    source.iter().map(|tool| (*tool).to_string()).collect()
}

fn find_bot_settings_entry<'a>(
    obj: &'a serde_json::Map<String, serde_json::Value>,
    token: &str,
) -> Option<(&'a String, &'a serde_json::Value)> {
    let canonical_key = discord_token_hash(token);
    if let Some((key, entry)) = obj.get_key_value(&canonical_key) {
        return Some((key, entry));
    }

    obj.iter().find(|(_, entry)| {
        entry
            .get("token")
            .and_then(|value| value.as_str())
            .map(|value| value == token)
            .unwrap_or(false)
    })
}

fn last_session_path_key(token_hash: &str, channel_id: u64) -> String {
    format!("discord:last_session:{token_hash}:{channel_id}")
}

#[derive(Clone, Debug)]
pub struct RoleBinding {
    pub role_id: String,
    pub prompt_file: String,
    pub provider: Option<ProviderKind>,
    /// Optional model override (e.g. "opus", "sonnet", "haiku", "o3")
    pub model: Option<String>,
    /// Optional reasoning effort for Codex (e.g. "low", "normal", "high", "xhigh")
    // #3034: config field carried through the role binding; the consumer that
    // applies per-role reasoning effort is not wired yet (the Codex path reads
    // effort from dispatch options today).
    #[allow(dead_code)]
    pub reasoning_effort: Option<String>,
    /// Whether this role may see peer-agent handoff guidance in the system prompt.
    pub peer_agents_enabled: bool,
    pub memory: ResolvedMemorySettings,
}

impl From<crate::services::channel_roles::RoleProjection> for RoleBinding {
    fn from(binding: crate::services::channel_roles::RoleProjection) -> Self {
        Self {
            role_id: binding.role_id,
            prompt_file: binding.prompt_file,
            provider: binding.provider,
            model: binding.model,
            reasoning_effort: binding.reasoning_effort,
            peer_agents_enabled: binding.peer_agents_enabled,
            memory: binding.memory,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PeerAgentInfo {
    pub role_id: String,
    pub display_name: String,
    pub keywords: Vec<String>,
    pub provider: Option<ProviderKind>,
    pub identity_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordBotLaunchConfig {
    pub hash_key: String,
    pub token: String,
    pub provider: ProviderKind,
}

fn config_path_for_write() -> Option<PathBuf> {
    Some(crate::config::resolved_config_path())
}

fn resolved_config_bot_name(config: &crate::config::Config, token: &str) -> Option<String> {
    let mut bot_names = config.discord.bots.keys().cloned().collect::<Vec<_>>();
    bot_names.sort();
    bot_names.into_iter().find(|name| {
        config
            .discord
            .bots
            .get(name)
            .and_then(|bot| resolve_bot_token(name, bot))
            .as_deref()
            == Some(token)
    })
}

fn resolve_bot_token(bot_name: &str, bot: &crate::config::BotConfig) -> Option<String> {
    bot.token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| crate::credential::read_bot_token(bot_name))
}
