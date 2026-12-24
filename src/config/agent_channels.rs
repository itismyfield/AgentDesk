//! Provider-keyed Discord channel bindings.
//!
//! Unknown keys intentionally round-trip so rolling deployments and future
//! provider adapters cannot silently discard configuration they do not yet
//! understand. Callers that require a supported provider must validate through
//! the canonical provider registry at their service boundary.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Deserialize)]
#[serde(untagged)]
enum ChannelEntry {
    Target(String),
    Binding(Box<AgentChannelConfig>),
}

impl<T: Into<String>> From<T> for AgentChannelConfig {
    fn from(target: T) -> Self {
        let target: String = target.into();
        let (id, name) = if target.trim().parse::<u64>().is_ok() {
            (Some(target), None)
        } else {
            (None, Some(target))
        };
        Self {
            id,
            name,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct AgentChannels {
    inner: BTreeMap<String, AgentChannelConfig>,
}

impl<'de> Deserialize<'de> for AgentChannels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        type Entries = BTreeMap<String, ChannelEntry>;
        let inner = Entries::deserialize(deserializer)?
            .into_iter()
            .map(|(key, entry)| match entry {
                ChannelEntry::Target(target) => (key, target.into()),
                ChannelEntry::Binding(binding) => (key, *binding),
            })
            .collect();
        Ok(Self { inner })
    }
}

impl AgentChannels {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new() -> Self {
        Self::default()
    }

    fn normalize_key(raw: &str) -> String {
        raw.trim().to_ascii_lowercase()
    }

    pub fn get(&self, id: &str) -> Option<&AgentChannelConfig> {
        self.inner.get(&Self::normalize_key(id))
    }

    pub fn insert(
        &mut self,
        id: impl AsRef<str>,
        channel: AgentChannelConfig,
    ) -> Option<AgentChannelConfig> {
        self.inner.insert(Self::normalize_key(id.as_ref()), channel)
    }

    #[cfg(test)]
    pub fn contains_key(&self, id: &str) -> bool {
        self.inner.contains_key(&Self::normalize_key(id))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with(mut self, id: impl AsRef<str>, channel: AgentChannelConfig) -> Self {
        self.insert(id, channel);
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &AgentChannelConfig)> {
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

    pub fn first_present(&self) -> Option<(&str, &AgentChannelConfig)> {
        self.iter().next()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentChannelConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub o_home: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Discord user authorized to use delegation cards in this channel.
    #[serde(
        deserialize_with = "deserialize_optional_u64",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_id: Option<u64>,
    #[serde(alias = "channel_name", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    /// Keep this channel's TUI output alarms separate from operational health.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e2e_cell: Option<bool>,
    /// Per-channel runtime override, using the provider runtime vocabulary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_agents: Option<bool>,
    /// Whether threads inherit this channel's role and placement policy.
    #[serde(skip_serializing_if = "is_true")]
    pub thread_inherit: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub a2ui_enabled: bool,
    #[serde(alias = "dispatchProfile", skip_serializing_if = "Option::is_none")]
    pub dispatch_profile: Option<String>,
    /// Optional per-channel worktree isolation override. When unset, Discord
    /// turns for a channel whose effective provider differs from the agent's
    /// main provider are isolated in a worktree.
    #[serde(alias = "isolateOverride", skip_serializing_if = "Option::is_none")]
    pub isolate_override: Option<bool>,
}

impl Default for AgentChannelConfig {
    fn default() -> Self {
        Self {
            id: None,
            o_home: None,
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
            aliases: Vec::new(),
            thread_inherit: true,
            a2ui_enabled: false,
        }
    }
}

impl AgentChannelConfig {
    pub fn target(&self) -> Option<String> {
        self.channel_id()
            .or_else(|| self.all_names().into_iter().next())
    }

    pub fn channel_id(&self) -> Option<String> {
        normalized_channel_value(self.id.clone()).filter(|value| value.parse::<u64>().is_ok())
    }

    pub fn channel_name(&self) -> Option<String> {
        normalized_channel_value(self.name.clone())
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for raw in self.name.iter().chain(&self.aliases) {
            if let Some(name) = normalized_channel_value(Some(raw.clone()))
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
        names
    }

    pub fn aliases(&self) -> Vec<String> {
        self.all_names()
    }

    pub fn prompt_file(&self) -> Option<String> {
        normalized_channel_value(self.prompt_file.clone())
    }

    pub fn workspace(&self) -> Option<String> {
        normalized_channel_value(self.workspace.clone())
    }

    pub fn provider(&self) -> Option<String> {
        normalized_channel_value(self.provider.clone())
    }

    pub fn tui_hosting(&self) -> Option<bool> {
        self.tui_hosting
    }

    /// Raw runtime override for validation and supported runtime selection.
    pub fn runtime_mode_raw(&self) -> Option<String> {
        normalized_channel_value(self.runtime.clone())
    }

    pub fn model(&self) -> Option<String> {
        normalized_channel_value(self.model.clone())
    }

    pub fn reasoning_effort(&self) -> Option<String> {
        normalized_channel_value(self.reasoning_effort.clone())
    }

    pub fn peer_agents(&self) -> Option<bool> {
        self.peer_agents
    }

    pub fn dispatch_profile(&self) -> Option<String> {
        normalize_dispatch_profile(self.dispatch_profile.clone())
    }

    pub fn isolate_override(&self) -> Option<bool> {
        self.isolate_override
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

pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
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
    let values = Option::<Vec<U64Like>>::deserialize(deserializer)?;
    Ok(values.map(|values| values.into_iter().filter_map(U64Like::into_u64).collect()))
}
