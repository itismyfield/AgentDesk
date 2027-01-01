use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::domain::ids::ChannelId;
use adk_runtime::credential::resolved_config_bot_name;

use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::DEFAULT_ALLOWED_TOOLS;

mod authorization;
mod content;
mod memory;
mod read;
mod validation;
mod write;

use super::DiscordBotSettings;
use super::agentdesk_config;
use super::org_schema;
use super::runtime_store::{bot_settings_path, discord_uploads_root};
use crate::domain::tool_text::normalize_allowed_tools;

use crate::domain::memory::ResolvedMemorySettings;
pub use crate::services::channel_roles::resolve_agent_memory_settings;
pub use crate::services::channel_roles::{SettingsChannel, resolve_workspace};
use crate::utils::discord::discord_token_hash;
use crate::utils::secret_file::ConfigLock;
pub use authorization::{author_authorized, check_auth, check_owner, user_is_authorized};
pub(super) use content::render_secretary_delegation;
pub use content::{
    channel_upload_dir, cleanup_channel_uploads, cleanup_old_uploads,
    load_shared_prompt_for_profile, read_canon_prompt,
};
pub(in crate::services::chat) use content::{
    load_role_prompt_with_status, load_shared_prompt_with_bindings, matching_profile_sections,
    render_profile_prompt_text,
};
pub use memory::memory_settings_for_binding;
pub use read::{load_bot_settings, load_last_session_path_async};
pub use read::{
    load_discord_bot_launch_configs, resolve_discord_bot_provider, resolve_discord_token_by_hash,
};
pub use validation::{
    BotChannelRoutingGuardFailure, bot_settings_allow_channel, channel_supports_provider,
    has_configured_channel_binding, receives, resolve_dispatch_profile, single_channel,
    validate_bot_channel_routing, validate_bot_channel_routing_with_provider_channel,
    validate_shared_channel_routing,
};
pub use validation::{
    channel_ai_among, channel_runtime_for_binding, list_registered_channel_bindings,
};
pub use validation::{direct_role_binding, resolve_role_binding};
pub use write::save_bot_settings;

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

#[derive(Clone, Debug, PartialEq)]
pub struct RoleBinding {
    pub role_id: String,
    pub prompt_file: String,
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    #[allow(dead_code)]
    pub reasoning_effort: Option<String>,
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

pub(super) fn lock_bot_settings() -> std::io::Result<(PathBuf, ConfigLock)> {
    const SETTINGS_LOCK_WAIT: Duration = Duration::from_secs(15);
    let json_path = bot_settings_path()
        .ok_or_else(|| std::io::Error::other("runtime 설정 저장 위치를 확인하지 못했어요."))?;
    if let Some(parent) = json_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let saving = ConfigLock::acquire(&json_path, SETTINGS_LOCK_WAIT)?;
    Ok((json_path, saving))
}

fn config_path_for_write() -> Option<PathBuf> {
    Some(crate::config::resolved_config_path())
}
