use serde::de::Deserializer;

use super::agent_channels::{is_true, normalized_channel_value};
use super::*;

pub const MEMORY_SERVERS: [&str; 2] = ["anchormind", "memento"];

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Secretary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretaryScope {
    Agent,
    LegacyChannel,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub o_home: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_memory_group",
        skip_serializing_if = "Option::is_none"
    )]
    pub memory_group: Option<String>,
    pub name: String,
    pub name_ko: Option<String>,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub claude: AgentClaudeConfig,
    #[serde(
        default,
        deserialize_with = "super::agent_channels::deserialize_channel",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<AgentChannelConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_keywords: Vec<String>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub peer_directory: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub link_previews: bool,
    pub avatar_emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_intake_node_labels: Option<Vec<String>>,
}

pub(super) fn deserialize_agents<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<Vec<AgentDef>, D::Error> {
    use serde::de::Error;
    Vec::<serde_yaml::Value>::deserialize(de)?
        .into_iter()
        .map(|mut row| {
            if let Some(mapping) = row.as_mapping_mut() {
                for key in [
                    "aliases",
                    "keywords",
                    "wake_word",
                    "voice_enabled",
                    "sensitivity_mode",
                    "voice",
                ] {
                    mapping.remove(key);
                }
            }
            AgentDef::deserialize(row).map_err(D::Error::custom)
        })
        .collect()
}

impl AgentDef {
    pub fn binding(&self) -> impl Iterator<Item = (&str, &AgentChannelConfig)> {
        self.channel.iter().map(|c| (self.provider.as_str(), c))
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct AgentClaudeConfig {
    #[serde(default)]
    pub code_mode: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SharedKnowledgeInjection {
    #[default]
    Auto,
    On,
    Off,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MemoryConfig {
    #[serde(default = "default_memory_backend")]
    pub backend: String,
    pub file: FileMemoryConfig,
    pub mcp: McpMemoryConfig,
    #[serde(skip_serializing_if = "is_default")]
    pub shared_knowledge_injection: SharedKnowledgeInjection,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct FileMemoryConfig {
    pub sak_path: String,
    pub ltm_root: String,
}

impl Default for FileMemoryConfig {
    fn default() -> Self {
        Self {
            sak_path: "memories/shared-agent-knowledge/shared_knowledge.md".into(),
            ltm_root: "memories/long-term".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct McpMemoryConfig {
    pub endpoint: String,
    pub access_key_env: String,
}

fn default_memory_backend() -> String {
    "auto".into()
}

impl Config {
    pub(crate) fn agent_bindings(
        &self,
    ) -> impl Iterator<Item = (u64, &str, &AgentChannelConfig, Option<&str>)> {
        self.agents.iter().filter_map(|a| {
            let c = a.channel.as_ref()?;
            let home = c
                .o_home
                .iter()
                .chain(&a.o_home)
                .map(|s| s.trim())
                .find(|v| !v.is_empty());
            Some((c.channel_id()?.parse().ok()?, a.provider.as_str(), c, home))
        })
    }

    pub fn secretary_scope(
        &self,
        channel_id: u64,
        bound_agent: Option<&str>,
    ) -> Option<SecretaryScope> {
        let mut roles = self
            .agents
            .iter()
            .filter(|agent| Some(agent.id.as_str()) == bound_agent);
        if roles
            .next()
            .is_some_and(|agent| agent.kind == Some(AgentKind::Secretary))
            && roles.next().is_none()
        {
            Some(SecretaryScope::Agent)
        } else {
            self.discord
                .secretary_channels
                .iter()
                .any(|id| id.trim().parse::<u64>().ok() == Some(channel_id))
                .then_some(SecretaryScope::LegacyChannel)
        }
    }

    pub(crate) fn memento_available(&self) -> bool {
        self.mcp_servers.iter().any(|(name, server)| {
            MEMORY_SERVERS.contains(&name.trim()) && !server.url.trim().is_empty()
        })
    }

    pub fn shared_knowledge_injection_enabled(&self) -> bool {
        match self.memory.as_ref().map(|m| m.shared_knowledge_injection) {
            Some(SharedKnowledgeInjection::On) => true,
            Some(SharedKnowledgeInjection::Off) => false,
            Some(SharedKnowledgeInjection::Auto) | None => !self.memento_available(),
        }
    }
}

fn deserialize_memory_group<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(normalized_channel_value)
}
