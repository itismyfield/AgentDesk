//! Provider-keyed Discord channel bindings.
//!
//! Unknown keys intentionally round-trip so rolling deployments and future
//! provider adapters cannot silently discard configuration they do not yet
//! understand. Callers that require a supported provider must validate through
//! the canonical provider registry at their service boundary.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum AgentChannel {
    Legacy(String),
    Detailed(Box<AgentChannelConfig>),
}

impl From<String> for AgentChannel {
    fn from(value: String) -> Self {
        Self::Legacy(value)
    }
}

impl From<&str> for AgentChannel {
    fn from(value: &str) -> Self {
        Self::Legacy(value.to_string())
    }
}

impl AgentChannel {
    pub fn target(&self) -> Option<String> {
        match self {
            Self::Legacy(raw) => normalized_channel_value(Some(raw.clone())),
            Self::Detailed(config) => config.target(),
        }
    }

    pub fn channel_id(&self) -> Option<String> {
        match self {
            Self::Legacy(raw) => normalized_channel_value(Some(raw.clone()))
                .filter(|value| value.parse::<u64>().is_ok()),
            Self::Detailed(config) => config.channel_id(),
        }
    }

    pub fn channel_name(&self) -> Option<String> {
        match self {
            Self::Legacy(raw) => {
                let value = normalized_channel_value(Some(raw.clone()))?;
                (value.parse::<u64>().is_err()).then_some(value)
            }
            Self::Detailed(config) => config.channel_name(),
        }
    }

    pub fn aliases(&self) -> Vec<String> {
        match self {
            Self::Legacy(raw) => normalized_channel_value(Some(raw.clone()))
                .into_iter()
                .filter(|value| value.parse::<u64>().is_err())
                .collect(),
            Self::Detailed(config) => config.all_names(),
        }
    }

    pub fn prompt_file(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalized_channel_value(config.prompt_file.clone()),
        }
    }

    pub fn workspace(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalized_channel_value(config.workspace.clone()),
        }
    }

    pub fn provider(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalized_channel_value(config.provider.clone()),
        }
    }

    pub fn tui_hosting(&self) -> Option<bool> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => config.tui_hosting,
        }
    }

    /// Raw runtime override for validation and supported runtime selection.
    pub fn runtime_mode_raw(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalized_channel_value(config.runtime.clone()),
        }
    }

    pub fn model(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalized_channel_value(config.model.clone()),
        }
    }

    pub fn reasoning_effort(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalized_channel_value(config.reasoning_effort.clone()),
        }
    }

    pub fn peer_agents(&self) -> Option<bool> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => config.peer_agents,
        }
    }

    pub fn dispatch_profile(&self) -> Option<String> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalize_dispatch_profile(config.dispatch_profile.clone()),
        }
    }

    pub fn isolate_override(&self) -> Option<bool> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => config.isolate_override,
        }
    }

    /// Returns the configured prompt-cache TTL selector in minutes, but only
    /// for the retained 5/60 buckets. Subscription Claude automatically
    /// requests the 1h TTL without an env override, so this value is currently
    /// inert for native sessions.
    pub fn cache_ttl_minutes(&self) -> Option<u32> {
        match self {
            Self::Legacy(_) => None,
            Self::Detailed(config) => normalize_cache_ttl_minutes(config.cache_ttl_minutes),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct AgentChannels {
    inner: BTreeMap<String, AgentChannel>,
}

impl AgentChannels {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new() -> Self {
        Self::default()
    }

    fn normalize_key(raw: &str) -> String {
        raw.trim().to_ascii_lowercase()
    }

    pub fn get(&self, id: &str) -> Option<&AgentChannel> {
        self.inner.get(&Self::normalize_key(id))
    }

    pub fn insert(&mut self, id: impl AsRef<str>, channel: AgentChannel) -> Option<AgentChannel> {
        self.inner.insert(Self::normalize_key(id.as_ref()), channel)
    }

    #[cfg(test)]
    pub fn contains_key(&self, id: &str) -> bool {
        self.inner.contains_key(&Self::normalize_key(id))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with(mut self, id: impl AsRef<str>, channel: AgentChannel) -> Self {
        self.insert(id, channel);
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &AgentChannel)> {
        self.inner
            .iter()
            .map(|(key, channel)| (key.as_str(), channel))
    }

    #[cfg(test)]
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.inner.keys().map(String::as_str)
    }

    /// Empty maps and maps whose channels have no usable target both count as
    /// empty for the parent config's serde skip contract.
    pub fn is_empty(&self) -> bool {
        self.inner
            .values()
            .all(|channel| channel.target().is_none())
    }

    pub fn first_present(&self) -> Option<(&str, &AgentChannel)> {
        self.iter().next()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct AgentChannelConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Discord user authorized to use delegation cards in this channel.
    #[serde(
        default,
        deserialize_with = "deserialize_optional_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_id: Option<u64>,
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
    /// Keep this channel's TUI output alarms separate from operational health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e2e_cell: Option<bool>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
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
            owner_id: None,
            name: None,
            prompt_file: None,
            workspace: None,
            provider: None,
            tui_hosting: None,
            e2e_cell: None,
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

/// Validate the cache TTL minutes config value (#1088).
/// Only `Some(5)` and `Some(60)` are accepted; other values return `None`.
pub fn normalize_cache_ttl_minutes(value: Option<u32>) -> Option<u32> {
    match value {
        Some(5) | Some(60) => value,
        _ => None,
    }
}

pub fn normalize_dispatch_profile(value: Option<String>) -> Option<String> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "lite" => Some("lite".to_string()),
        "full" | "off" | "default" => Some("full".to_string()),
        _ => None,
    }
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn is_true(value: &bool) -> bool {
    *value
}

pub(super) fn normalized_channel_value(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum U64Like {
    Int(u64),
    String(String),
}

impl U64Like {
    fn into_u64(self) -> Option<u64> {
        match self {
            Self::Int(value) => Some(value),
            Self::String(raw) => raw.trim().parse::<u64>().ok(),
        }
    }
}

pub(super) fn deserialize_optional_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<U64Like>::deserialize(deserializer)?.and_then(U64Like::into_u64))
}

pub(super) fn deserialize_optional_u64_vec<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<u64>>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(
        Option::<Vec<U64Like>>::deserialize(deserializer)?.map(|values| {
            values
                .into_iter()
                .filter_map(U64Like::into_u64)
                .collect::<Vec<_>>()
        }),
    )
}
