use super::{default_true, is_false, is_true, normalized_channel_value};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AgentChannelConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(
        default,
        alias = "channel_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    /// Per-channel runtime override, using the provider runtime vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_agents: Option<bool>,
    /// Whether threads inherit this channel's role and placement policy.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub thread_inherit: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub a2ui_enabled: bool,
    #[serde(
        default,
        alias = "dispatchProfile",
        skip_serializing_if = "Option::is_none"
    )]
    pub dispatch_profile: Option<String>,
    /// Optional per-channel worktree isolation override. When unset, Discord
    /// turns for a channel whose effective provider differs from the agent's
    /// main provider are isolated in a worktree.
    #[serde(
        default,
        alias = "isolateOverride",
        skip_serializing_if = "Option::is_none"
    )]
    pub isolate_override: Option<bool>,
    /// Retained Anthropic prompt-cache TTL selector (#1088). Only `5` or `60`
    /// minutes are valid. Subscription Claude automatically requests the 1h
    /// TTL without an env override, so this field is currently inert for
    /// native sessions.
    #[serde(
        default,
        alias = "cacheTtlMinutes",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_ttl_minutes: Option<u32>,
}

impl Default for AgentChannelConfig {
    fn default() -> Self {
        Self {
            id: None,
            name: None,
            prompt_file: None,
            workspace: None,
            provider: None,
            tui_hosting: None,
            runtime: None,
            model: None,
            reasoning_effort: None,
            peer_agents: None,
            dispatch_profile: None,
            isolate_override: None,
            cache_ttl_minutes: None,
            aliases: Vec::new(),
            thread_inherit: true,
            a2ui_enabled: false,
        }
    }
}

impl AgentChannelConfig {
    pub fn target(&self) -> Option<String> {
        self.channel_id()
            .or_else(|| self.channel_name())
            .or_else(|| {
                self.aliases
                    .iter()
                    .find_map(|alias| normalized_channel_value(Some(alias.clone())))
            })
    }

    pub fn channel_id(&self) -> Option<String> {
        normalized_channel_value(self.id.clone()).filter(|value| value.parse::<u64>().is_ok())
    }

    pub fn channel_name(&self) -> Option<String> {
        normalized_channel_value(self.name.clone())
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(name) = self.channel_name() {
            names.push(name);
        }
        for alias in &self.aliases {
            if let Some(alias) = normalized_channel_value(Some(alias.clone())) {
                if !names.contains(&alias) {
                    names.push(alias);
                }
            }
        }
        names
    }
}
