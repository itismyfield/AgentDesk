use serde::de::Deserializer;

use super::agent_channels::is_true;
use super::*;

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
pub struct AgentDef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub o_home: Option<String>,
    /// Shared Memento workspace; absent or blank retains the legacy cwd scope.
    #[serde(
        default,
        deserialize_with = "deserialize_memory_group",
        skip_serializing_if = "Option::is_none"
    )]
    pub memory_group: Option<String>,
    pub name: String,
    #[serde(default)]
    pub name_ko: Option<String>,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub claude: AgentClaudeConfig,
    #[serde(default, skip_serializing_if = "AgentChannels::is_empty")]
    pub channels: AgentChannels,
    /// Peer discovery terms, separate from `keywords`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_keywords: Vec<String>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub peer_directory: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub link_previews: bool,
    #[serde(default)]
    pub avatar_emoji: Option<String>,
    /// Cluster intake node-affinity labels (#3667). When set and non-empty,
    /// intake for this agent's channels is routed to an online worker node whose
    /// labels satisfy this list; `Some([])` means no preference (intake stays on
    /// the leader). `None` (key absent from yaml) leaves any existing DB value
    /// untouched on sync, so an out-of-band label is never wiped. Maps to the
    /// `agents.preferred_intake_node_labels` JSONB column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_intake_node_labels: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct AgentClaudeConfig {
    #[serde(default)]
    pub code_mode: bool,
}

/// `memory.shared_knowledge_injection`: whether the SAK file goes into agent prompts.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SharedKnowledgeInjection {
    /// Inject only when the agents lack the Memento MCP.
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
    #[serde(default = "default_sak_path")]
    pub sak_path: String,
    #[serde(default = "default_sam_path")]
    pub sam_path: String,
    #[serde(default = "default_ltm_root")]
    pub ltm_root: String,
}

impl Default for FileMemoryConfig {
    fn default() -> Self {
        Self {
            sak_path: default_sak_path(),
            sam_path: default_sam_path(),
            ltm_root: default_ltm_root(),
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
fn default_sak_path() -> String {
    "memories/shared-agent-knowledge/shared_knowledge.md".into()
}
fn default_sam_path() -> String {
    "memories/shared-agent-memory".into()
}
fn default_ltm_root() -> String {
    "memories/long-term".into()
}

impl Config {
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

    /// Memento is available when the MCP catalog handed to agents (yaml, or the
    /// default server added when `MEMENTO_ACCESS_KEY` is set) names `memento` with a URL.
    pub(crate) fn memento_available(&self) -> bool {
        self.mcp_servers
            .iter()
            .any(|(name, server)| name.trim() == "memento" && !server.url.trim().is_empty())
    }

    /// The SAK file is the memory fallback for deployments without Memento.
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
    Ok(Option::<String>::deserialize(deserializer)?
        .map(|group| group.trim().to_owned())
        .filter(|group| !group.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_previews_default_to_off_and_round_trip_enabled() {
        for (field, expected) in [
            ("", false),
            ("link_previews: false", false),
            ("link_previews: true", true),
        ] {
            let agent: AgentDef =
                serde_yaml::from_str(&format!("id: test\nname: Test\n{field}\n")).unwrap();
            assert_eq!(agent.link_previews, expected);
            let yaml = serde_yaml::to_string(&agent).unwrap();
            assert_eq!(yaml.contains("link_previews:"), expected);
            assert_eq!(serde_yaml::from_str::<AgentDef>(&yaml).unwrap(), agent);
        }
    }

    #[test]
    fn memory_group_parsing_and_round_trip_preserve_old_formats() {
        for (field, expected) in [
            ("", None),
            ("memory_group: ''", None),
            ("memory_group: '   '", None),
            ("memory_group: null", None),
            ("memory_group: ' cookingheart '", Some("cookingheart")),
        ] {
            let agent: AgentDef = serde_yaml::from_str(&format!(
                "id: ch-td\nname: Test\nfuture_key: ignored\n{field}\n"
            ))
            .unwrap();
            assert_eq!(agent.memory_group.as_deref(), expected);
            let yaml = serde_yaml::to_string(&agent).unwrap();
            assert_eq!(yaml.contains("memory_group:"), expected.is_some());
            assert_eq!(serde_yaml::from_str::<AgentDef>(&yaml).unwrap(), agent);
        }
        assert!(
            serde_yaml::from_str::<AgentDef>("id: ch-td\nname: Test\nmemory_group: []").is_err()
        );
    }
}
