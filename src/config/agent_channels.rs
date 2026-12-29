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

pub(super) fn deserialize_channel<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<Option<AgentChannelConfig>, D::Error> {
    Ok(
        Option::<ChannelEntry>::deserialize(de)?.map(|entry| match entry {
            ChannelEntry::Target(target) => target.into(),
            ChannelEntry::Binding(binding) => *binding,
        }),
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChannelExecution {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct AgentChannelConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub o_home: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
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
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ChannelExecution>,
    #[serde(alias = "tuiHosting", skip_serializing_if = "Option::is_none")]
    pub tui_hosting: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub e2e_cell: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_agents: Option<bool>,
    #[serde(skip_serializing_if = "is_true")]
    pub thread_inherit: bool,
    #[serde(alias = "dispatchProfile", skip_serializing_if = "Option::is_none")]
    pub dispatch_profile: Option<String>,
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
            providers: BTreeMap::new(),
            tui_hosting: None,
            e2e_cell: None,
            runtime: None,
            peer_agents: None,
            dispatch_profile: None,
            isolate_override: None,
            aliases: Vec::new(),
            thread_inherit: true,
        }
    }
}

impl AgentChannelConfig {
    pub fn target(&self) -> Option<String> {
        self.channel_id()
            .or_else(|| self.all_names().into_iter().next())
    }

    pub fn channel_id(&self) -> Option<String> {
        normalized_channel_value(self.id.clone())?
            .parse::<std::num::NonZeroU64>()
            .ok()
            .map(|id| id.to_string())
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

    pub fn execution(&self, provider: &str) -> Option<&ChannelExecution> {
        self.providers.get(provider).or_else(|| match provider {
            "antigravity" => self.providers.get("agy"),
            "agy" => self.providers.get("antigravity"),
            _ => None,
        })
    }

    pub fn tui_hosting(&self, provider: &str) -> Option<bool> {
        self.execution(provider)
            .and_then(|p| p.tui_hosting)
            .or(self.tui_hosting)
    }

    pub fn runtime_mode_raw(&self, provider: &str) -> Option<String> {
        normalized_channel_value(
            self.execution(provider)
                .and_then(|p| p.runtime.clone())
                .or_else(|| self.runtime.clone()),
        )
    }

    pub fn model(&self, provider: &str) -> Option<String> {
        normalized_channel_value(self.execution(provider)?.model.clone())
    }

    pub fn reasoning_effort(&self, provider: &str) -> Option<String> {
        normalized_channel_value(self.execution(provider)?.reasoning_effort.clone())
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
