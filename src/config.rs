use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

fn ignore_retired<'de, D: serde::Deserializer<'de>>(input: D) -> Result<(), D::Error> {
    <serde::de::IgnoredAny as serde::Deserialize>::deserialize(input)?;
    warn_retired();
    Ok(())
}

fn warn_retired() {
    static NOTICE: std::sync::Once = std::sync::Once::new();
    if tracing::enabled!(tracing::Level::WARN) {
        NOTICE
            .call_once(|| tracing::warn!("Retired terminal settings found. Use session settings."));
    }
}

pub mod decision_gate;
pub mod decisions;
pub(crate) mod runtime_settings;
pub mod runtime_validation;
pub use runtime_settings::{
    AgyAcpConfig, ProviderConfig, RuntimeMode, RuntimeSettingsConfig, ToolCardsConfig, TuiOConfig,
    TurnConfig, WriterChannelsConfig, channel_effective_tui_request, default_provider_tui_hosting,
};
pub(crate) use runtime_settings::{
    channel_runtime_mode_explicit, effective_tui_request, tui_binding_ids,
};
#[cfg(any(test, feature = "test-support"))]
pub use runtime_validation::test_support as runtime_validation_fixtures;

mod agent_memory;
pub use agent_memory::{
    AgentClaudeConfig, AgentDef, AgentKind, FileMemoryConfig, MEMORY_SERVERS, McpMemoryConfig,
    MemoryConfig, SecretaryScope, SharedKnowledgeInjection,
};
mod agent_channels;
pub use agent_channels::{AgentChannelConfig, AgentChannels, normalize_dispatch_profile};
use agent_channels::{default_true, is_default};
mod discord;
pub use discord::{
    AUTO_EFFORT_LEVELS, AutoDifficultyConfig, AutoModelsConfig, AutoProviderTiersConfig, BotConfig,
    DiscordBotAuthConfig, DiscordConfig,
};
mod channel_alias;
pub use channel_alias::{channel_snowflake, resolve_channel_alias};
pub mod runtime_profile;
pub mod test_instance;
pub use runtime_profile::{ClusterConfig, ClusterIntakeRoutingConfig, RuntimeProfile};
mod cluster_role;
pub use cluster_role::ClusterRole;
mod cluster_types;
pub use cluster_types::*;
mod session_idle;
pub use session_idle::SessionIdleConfig;
pub mod session_hosts;
pub use session_hosts::SessionHostsConfig;
pub mod config_path;
mod database_values;
pub mod disk_write;
mod github_settings;
mod kanban_review;
mod mcp_values;
mod mobile;
mod onboarding;
mod peer_filter;
mod prompt_manifest_retention;
pub mod reload_classes;
pub mod remote_agents;
pub use mobile::{MobileAccess, MobileConfig};
pub mod retired_providers;
mod routines_config;
mod server_surface;
pub mod transcript_homes;
pub use config_path::resolved_config_path;
pub use database_values::DatabaseConfig;
pub use disk_write::render_config_for_path;
pub use disk_write::save_to_path;
mod integrations;
pub use github_settings::GitHubConfig;
pub use integrations::{GoogleCalendarConfig, IntegrationsConfig, RemindersConfig};
pub use kanban_review::KanbanConfig;
pub use mcp_values::{McpServerAuthConfig, McpServerAuthType, McpServerConfig};
pub use onboarding::OnboardingConfig;
pub use peer_filter::PeerFilterMode;
pub use prompt_manifest_retention::{PromptManifestRetentionConfig, PromptManifestVisibilityKind};
pub use routines_config::RoutinesConfig;
pub use server_surface::{BrowserGuardMode, ServerConfig};
pub mod workspaces;
pub use workspaces::{CloudConfig, JudgeEval, ProjectsConfig, WorkspaceConfig};

pub fn default_workspace(role_id: &str) -> Option<String> {
    let root = runtime_root()?;
    Some(root.join("workspaces").join(role_id).display().to_string())
}

pub fn configured_workspaces() -> Vec<String> {
    let Some(config) = runtime_config_optional() else {
        return Vec::new();
    };

    let mut seen = std::collections::HashSet::new();
    let mut workspaces = Vec::new();
    for agent in &config.agents {
        for (_provider_key, channel) in agent.channels.iter() {
            let Some(workspace) = channel
                .workspace()
                .map(|value| crate::utils::format::expand_tilde_string(&value))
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

pub fn snapshot() -> Option<std::sync::Arc<Config>> {
    crate::config_live_reload::current()
}

pub fn session_idle() -> SessionIdleConfig {
    snapshot()
        .map(|config| config.session_idle)
        .unwrap_or_default()
}

pub fn runtime_config() -> Config {
    snapshot()
        .map(|config| (*config).clone())
        .unwrap_or_else(load_graceful)
}

pub fn runtime_config_optional() -> Option<Config> {
    snapshot()
        .map(|config| (*config).clone())
        .or_else(|| config_path::load_runtime_config_file().map(|(config, _)| config))
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RuntimeConfigSource {
    pub(crate) path: PathBuf,
}

#[cfg(any(test, feature = "test-support"))]
#[path = "config/snapshot_reader_support.rs"]
pub mod snapshot_reader_support;

#[cfg(all(test, unix))]
#[path = "config/snapshot_reader_tests.rs"]
pub(crate) mod snapshot_reader_tests;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Config {
    #[serde(skip)]
    pub(crate) runtime_source: Option<RuntimeConfigSource>,
    pub server: ServerConfig,
    #[serde(default)]
    pub decision_gate: decision_gate::DecisionGateConfig,
    #[serde(default)]
    pub discord: DiscordConfig,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub mcp_servers: BTreeMap<String, McpServerConfig>,
    #[serde(default)]
    pub agents: Vec<AgentDef>,
    #[serde(default)]
    pub github: GitHubConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub integrations: IntegrationsConfig,
    #[serde(default)]
    pub data: DataConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub cluster: ClusterConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub kanban: KanbanConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub runtime: RuntimeSettingsConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub routines: RoutinesConfig,
    #[serde(default, skip_serializing_if = "OnboardingConfig::is_empty")]
    pub onboarding: OnboardingConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryConfig>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub prompt_manifest_retention: PromptManifestRetentionConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tui_o: Option<TuiOConfig>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub session_idle: SessionIdleConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub session_hosts: SessionHostsConfig,
    #[serde(
        default,
        skip_serializing_if = "remote_agents::RemoteAgentsConfig::is_empty"
    )]
    pub remote_agents: remote_agents::RemoteAgentsConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub mobile: MobileConfig,
    #[serde(default, skip_serializing_if = "AgyAcpConfig::is_default")]
    pub agy_acp: AgyAcpConfig,
    #[serde(default, skip_serializing_if = "is_default")]
    pub projects: ProjectsConfig,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspaces: BTreeMap<String, WorkspaceConfig>,
    #[serde(default = "default_true")]
    pub config_hot_reload: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct DataConfig {
    #[serde(default = "default_data_dir")]
    pub dir: PathBuf,
}

enum_labels!(
    #[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum ClusterIntakeRoutingMode {
        Disabled => "disabled",
        #[default]
        Observe => "observe",
        Enforce => "enforce",
    }
    pub fn as_str(self) -> &'static str
);

fn default_intake_forward_pre_claim_timeout_secs() -> u64 {
    12
}

fn default_intake_stale_claim_recovery_secs() -> u64 {
    60
}

fn default_intake_max_attempts_per_message() -> u32 {
    5
}
fn default_intake_retry_authorization_secs() -> u64 {
    300
}

#[cfg(test)]
mod cluster_config_tests {
    use super::{ClusterConfig, ClusterIntakeRoutingMode};

    #[test]
    fn cluster_nodes_parse_forwarding_consent() {
        let config: ClusterConfig = serde_yaml::from_str(
            r#"
enabled: true
nodes:
  worker-a-release:
    trusted_forward_origin: "http://worker-a.example:8791"
    allow_private_forwarding: true
    allow_insecure_http_forwarding: true
"#,
        )
        .expect("cluster node config parses");

        assert_eq!(
            config.nodes["worker-a-release"]
                .trusted_forward_origin
                .as_deref(),
            Some("http://worker-a.example:8791")
        );
        assert!(config.nodes["worker-a-release"].allow_private_forwarding);
        assert!(config.nodes["worker-a-release"].allow_insecure_http_forwarding);
        let defaults: ClusterConfig = serde_yaml::from_str(
            "nodes:\n  worker-default:\n    trusted_forward_origin: https://worker.example:8791\n",
        )
        .expect("new forwarding flags preserve config compatibility");
        assert!(!defaults.nodes["worker-default"].allow_private_forwarding);
        assert!(!defaults.nodes["worker-default"].allow_insecure_http_forwarding);
    }

    #[test]
    fn cluster_intake_routing_parses_defaults_and_yaml_fields() {
        let default_config: ClusterConfig =
            serde_yaml::from_str("enabled: true\n").expect("cluster config parses");
        assert!(!default_config.intake_routing.enabled);
        assert_eq!(
            default_config.intake_routing.mode,
            ClusterIntakeRoutingMode::Observe
        );
        assert_eq!(
            default_config.intake_routing.forward_pre_claim_timeout_secs,
            12
        );
        assert_eq!(default_config.intake_routing.stale_claim_recovery_secs, 60);
        assert_eq!(default_config.intake_routing.max_attempts_per_message, 5);
        assert_eq!(default_config.intake_routing.retry_authorization_secs, 300);
        assert!(
            default_config
                .intake_routing
                .owner_authority_channel_ids
                .is_empty()
        );

        let config: ClusterConfig = serde_yaml::from_str(
            r#"
enabled: true
intake_routing:
  enabled: true
  mode: enforce
  owner_authority_channel_ids:
    - "123456789012345678"
    - "223456789012345678"
  forward_pre_claim_timeout_secs: 13
  stale_claim_recovery_secs: 61
  max_attempts_per_message: 7
"#,
        )
        .expect("cluster intake routing config parses");

        assert!(config.intake_routing.enabled);
        assert_eq!(
            config.intake_routing.mode,
            ClusterIntakeRoutingMode::Enforce
        );
        assert_eq!(
            config.intake_routing.owner_authority_channel_ids,
            ["123456789012345678", "223456789012345678"]
        );
        assert_eq!(config.intake_routing.forward_pre_claim_timeout_secs, 13);
        assert_eq!(config.intake_routing.stale_claim_recovery_secs, 61);
        assert_eq!(config.intake_routing.max_attempts_per_message, 7);
        assert_eq!(config.intake_routing.retry_authorization_secs, 300);

        let invalid: Result<ClusterConfig, _> = serde_yaml::from_str(
            r#"
intake_routing:
  mode: maybe
"#,
        );
        assert!(invalid.is_err());

        let unknown_scope_key: Result<ClusterConfig, _> = serde_yaml::from_str(
            r#"
intake_routing:
  owner_authority_channel_idz: ["123"]
"#,
        );
        assert!(unknown_scope_key.is_err());
    }
}

pub const MAX_INTAKE_SWEEP_CUTOFF_SECS: u64 = i64::MAX as u64 / 1_000_000_000;
pub const INTAKE_DELIVERY_SWEEP_INITIAL_DELAY_SECS: u64 = 120;
pub const INTAKE_DELIVERY_SWEEP_LOCK_TIMEOUT_SECS: u64 = 3;

#[cfg(test)]
mod runtime_hook_registry_config_tests {
    use super::*;

    #[test]
    fn provider_values_keep_yaml_contract() {
        let parsed: Config = serde_yaml::from_str(concat!(
            "server: {}\nproviders:\n",
            "  claude: {tuiHosting: false, runtime: pipe, transcript_homes: [/old/.claude]}\n",
            "  codex: {}\n",
        ))
        .unwrap();
        assert_eq!(parsed.providers["claude"].tui_hosting, Some(false));
        assert_eq!(parsed.providers["codex"], ProviderConfig::default());
        assert!(!parsed.provider_tui_hosting_enabled(" CLAUDE "));
        assert!(Config::default().provider_tui_hosting_enabled(" CLAUDE "));

        let yaml = serde_yaml::to_string(&parsed).unwrap();
        let serialized: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let expected: serde_yaml::Value = serde_yaml::from_str(
            "claude: {tui_hosting: false, runtime: pipe, transcript_homes: [/old/.claude]}\ncodex: {}\n",
        )
        .unwrap();
        assert_eq!(serialized["providers"], expected);
        let reparsed: Config = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(reparsed.providers, parsed.providers);
    }

    #[test]
    fn retired_voice_keys_load_on_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        std::fs::write(
            &path,
            concat!(
                "server: {}\nvoice: {enabled: true, lobby_channel_id: '1'}\n",
                "meeting: {channel_name: fixture, available_agents: []}\n",
                "automation: {enabled: true, strategy_mode: direct-first}\n",
                "escalation: {mode: scheduled, schedule: {timezone: Mars/Olympus}}\n",
                "providers:\n  codex: {remote_ssh_enabled: true, remoteSshEnabled: true}\n",
                "runtime:\n  relay_authority_mode: enforce\n  relay_authority_cohort_percent: 100\n",
                "  intake_delivery_settlement: enforce\n  active_session_audit_enabled: true\n",
                "  active_session_audit_stale_secs: invalid\n  active_session_audit_max_candidates: invalid\n",
                "  native_clear_enabled: true\n  native_clear_channels: [42]\n",
                "  channel_ingress_shadow_enabled: true\n  channel_ingress_shadow_channels: [41, 42]\n",
                "  tui_hook_registry_enabled: true\n  codex_rollout_index_cache_enabled: true\n",
                "  tui_hook_buffer_ttl_secs: 60\n  tui_unclaimed_stop_delay_ms: 1500\n",
                "agents:\n  - id: a\n    name: A\n    aliases: [x]\n    wake_word: w\n",
                "    voice_enabled: false\n    sensitivity_mode: conservative\n    voice: {channel_id: '2'}\n",
                "    channels:\n      claude: {id: '41'}\n",
            ),
        )
        .unwrap();
        let loaded = load_from_path(&path).expect("retired voice keys must not fail config load");
        assert_eq!(loaded.agents.len(), 1);
        assert!(is_default(&loaded.runtime));
        assert_eq!(loaded.providers["codex"], ProviderConfig::default());
        assert!(
            !render_config_for_path(&path, &loaded)
                .unwrap()
                .contains("voice")
        );
    }

    #[test]
    fn intake_delivery_sweep_cutoffs_clamp_before_chrono_conversion() {
        let runtime = RuntimeSettingsConfig {
            intake_delivery_sweep_dispatched_cutoff_secs: Some(u64::MAX),
            intake_delivery_sweep_spawned_cutoff_secs: Some(u64::MAX),
            ..RuntimeSettingsConfig::default()
        };
        let (dispatched, spawned, _) = runtime.intake_delivery_sweep_settings();
        assert_eq!(
            (dispatched, spawned),
            (MAX_INTAKE_SWEEP_CUTOFF_SECS, MAX_INTAKE_SWEEP_CUTOFF_SECS)
        );
    }
}

mod compiled_defaults {
    use serde::Deserialize;

    #[derive(Deserialize)]
    pub struct Defaults {
        pub port: u16,
        pub host: String,
        pub loopback: String,
    }

    static JSON: &str = include_str!("../defaults.json");

    pub fn load() -> Defaults {
        serde_json::from_str(JSON).expect("defaults.json must be valid")
    }
}

fn default_provider() -> String {
    "claude".into()
}
fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("agentdesk")
}
fn default_cluster_heartbeat_interval_secs() -> u64 {
    10
}
pub fn default_cluster_lease_ttl_secs() -> u64 {
    30
}
fn default_gateway_yield_grace_secs() -> u64 {
    90
}

pub fn local_api_url(port: u16, path: &str) -> String {
    format!("http://{}:{}{}", ServerConfig::loopback(), port, path)
}

pub fn loopback() -> String {
    ServerConfig::loopback()
}

mod runtime_root_guard;

pub fn runtime_root() -> Option<std::path::PathBuf> {
    runtime_root_guard::resolve(dirs::home_dir)
}

pub fn dcserver_log_path() -> Option<PathBuf> {
    runtime_root().map(|root| root.join("logs").join("dcserver.stdout.log"))
}

#[cfg(test)]
mod runtime_root_tests;

#[cfg(test)]
mod routine_config_unit_tests {
    use super::*;

    #[test]
    fn routine_script_dirs_preserve_default_then_operator_order() {
        let config = RoutinesConfig {
            additional_dirs: vec![
                PathBuf::from("/Users/user/routines"),
                PathBuf::from("./routines"),
                PathBuf::from("/Volumes/ops/agentdesk-routines"),
            ],
            ..RoutinesConfig::default()
        };

        assert_eq!(
            config.script_dirs(),
            vec![
                PathBuf::from("./routines"),
                PathBuf::from("/Users/user/routines"),
                PathBuf::from("/Volumes/ops/agentdesk-routines")
            ]
        );
    }

    #[test]
    fn stale_paused_knobs_default_to_disabled_alert_preserving_prior_behavior() {
        let config: RoutinesConfig = serde_json::from_str("{}").expect("empty routines config");
        assert_eq!(config.stale_paused_alert_secs, 0);
        assert_eq!(config.stale_paused_alert_ttl_secs, 24 * 60 * 60);
        assert_eq!(config, RoutinesConfig::default());
    }

    #[test]
    fn database_foreground_reserve_default_is_consistent_across_paths() {
        use super::database_values::default_database_foreground_reserve;

        assert_eq!(DatabaseConfig::default().foreground_reserve, 6);
        assert_eq!(default_database_foreground_reserve(), 6);

        let from_empty: DatabaseConfig = serde_json::from_str("{}").expect("empty database config");
        assert_eq!(from_empty.foreground_reserve, 6);
        assert_eq!(from_empty, DatabaseConfig::default());
    }
}

impl Default for DataConfig {
    fn default() -> Self {
        Self {
            dir: default_data_dir(),
        }
    }
}

const DEFAULT_MEMENTO_MCP_URL: &str = "http://127.0.0.1:57332/mcp";
const DEFAULT_MEMENTO_MCP_TOKEN_ENV_VAR: &str = "MEMENTO_ACCESS_KEY";

pub(crate) fn allows_host_defaults() -> bool {
    !test_instance::requested()
}

pub fn read_secret(name: &str) -> Option<String> {
    use crate::domain::bot_role::is_valid_bot_name;
    use crate::utils::secret_file::read_trimmed_token;
    if let Some(file) = name.strip_prefix("file:") {
        let root = runtime_root().filter(|_| is_valid_bot_name(file))?;
        return read_trimmed_token(&crate::runtime_layout::credential_dir(&root).join(file));
    }
    let value = std::env::var(name).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn env_var_is_present(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

fn default_memento_mcp_server() -> Option<(String, McpServerConfig)> {
    (allows_host_defaults() && env_var_is_present(DEFAULT_MEMENTO_MCP_TOKEN_ENV_VAR)).then(|| {
        (
            MEMORY_SERVERS[1].to_string(),
            McpServerConfig {
                url: DEFAULT_MEMENTO_MCP_URL.to_string(),
                auth: Some(McpServerAuthConfig {
                    auth_type: McpServerAuthType::Bearer,
                    token_env_var: Some(DEFAULT_MEMENTO_MCP_TOKEN_ENV_VAR.to_string()),
                }),
            },
        )
    })
}

impl Config {
    fn with_runtime_source(mut self, path: &Path) -> Self {
        self.runtime_source = Some(RuntimeConfigSource {
            path: std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()),
        });
        self
    }

    fn apply_runtime_defaults(mut self) -> Self {
        let file_only = matches!(&self.memory, Some(memory) if memory.backend == "file");
        if let Some((name, server)) =
            default_memento_mcp_server().filter(|_| !file_only && !self.memento_available())
        {
            self.mcp_servers.entry(name).or_insert(server);
        }
        self
    }

    fn resolve_runtime_relative_paths(mut self, runtime_root: Option<&Path>) -> Self {
        let Some(root) = runtime_root else {
            return self;
        };
        self.data.dir = resolve_runtime_path(root, &self.data.dir);
        self.routines.dir = resolve_runtime_path(root, &self.routines.dir);
        self.routines.additional_dirs = self
            .routines
            .additional_dirs
            .into_iter()
            .map(|dir| resolve_runtime_path(root, &dir))
            .collect();
        self
    }
}

fn resolve_runtime_path(root: &Path, raw: &Path) -> PathBuf {
    let expanded = crate::runtime_layout::expand_user_path(&raw.to_string_lossy())
        .unwrap_or_else(|| raw.to_path_buf());
    if expanded.is_absolute() {
        expanded
    } else {
        root.join(expanded)
    }
}

fn runtime_root_for_config_path(path: &Path) -> Option<PathBuf> {
    if let Ok(override_root) = std::env::var("AGENTDESK_ROOT_DIR") {
        let trimmed = override_root.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let file_name = path.file_name()?;
    if file_name != OsStr::new("agentdesk.yaml") {
        return None;
    }
    let parent = path.parent()?;
    if parent.file_name() == Some(OsStr::new("config")) {
        return parent.parent().map(Path::to_path_buf);
    }
    Some(parent.to_path_buf())
}

impl Default for Config {
    fn default() -> Self {
        Self {
            runtime_source: None,
            server: ServerConfig::default(),
            decision_gate: decision_gate::DecisionGateConfig::default(),
            discord: DiscordConfig::default(),
            providers: std::collections::BTreeMap::new(),
            shared_prompt: None,
            mcp_servers: std::collections::BTreeMap::new(),
            agents: Vec::new(),
            github: GitHubConfig::default(),
            integrations: IntegrationsConfig::default(),
            data: DataConfig::default(),
            database: DatabaseConfig::default(),
            cluster: ClusterConfig::default(),
            kanban: KanbanConfig::default(),
            runtime: RuntimeSettingsConfig::default(),
            routines: RoutinesConfig::default(),
            onboarding: OnboardingConfig::default(),
            memory: None,
            prompt_manifest_retention: PromptManifestRetentionConfig::default(),
            tui_o: None,
            session_idle: SessionIdleConfig::default(),
            session_hosts: SessionHostsConfig::default(),
            remote_agents: Default::default(),
            mobile: Default::default(),
            agy_acp: Default::default(),
            projects: ProjectsConfig::default(),
            workspaces: BTreeMap::new(),
            config_hot_reload: default_true(),
        }
        .apply_runtime_defaults()
    }
}

pub fn load() -> Result<Config> {
    let config = load_from_path(&resolved_config_path())?;
    std::fs::create_dir_all(&config.data.dir)?;
    Ok(config)
}

fn redacted_yaml_error(error: serde_yaml::Error) -> anyhow::Error {
    let detail = error.to_string();
    let quoted =
        regex::Regex::new(r#""(?:\\.|[^"\\])*"|`[^`]*`"#).expect("static yaml diagnostic pattern");
    anyhow::Error::msg(crate::utils::redact::redact_known_secrets(
        &quoted.replace_all(&detail, "***"),
    ))
}

pub fn load_from_path(path: &Path) -> Result<Config> {
    crate::utils::redact::register_common_env_secrets();
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read config {}", path.display()))?;
    let config = serde_yaml::from_str::<Config>(&contents)
        .map_err(redacted_yaml_error)
        .with_context(|| format!("Failed to parse config {}", path.display()))?;
    let runtime_root = runtime_root_for_config_path(path);
    let config = config
        .with_runtime_source(path)
        .apply_runtime_defaults()
        .resolve_runtime_relative_paths(runtime_root.as_deref());
    register_config_secrets(&config);
    audit_config_file_permissions_if_secret_bearing(path, &config);
    validate_config(&config).with_context(|| format!("Invalid config {}", path.display()))?;
    Ok(config)
}

pub fn validate_config(config: &Config) -> Result<()> {
    test_instance::environment::validate_config(config).map_err(anyhow::Error::msg)?;
    runtime_validation::validate(config)?;
    config.discord.auto_models.validate()?;
    config.cluster.runtime_profile.validate(&config.cluster)?;
    session_hosts::validate(config)?;
    anyhow::ensure!(
        config
            .cluster
            .instance_id
            .iter()
            .chain(config.cluster.gateway_preferred_instance_id.iter())
            .chain(config.cluster.nodes.keys())
            .all(|id| !id.trim().starts_with("cloud:"))
            && (config.cluster.node_name().is_some()
                || !std::env::var("AGENTDESK_INSTANCE_ID")
                    .is_ok_and(|id| id.trim().starts_with("cloud:"))),
        "cluster node names: cloud: is reserved for cloud locations"
    );
    workspaces::validate(&config.projects, &config.workspaces)?;
    config.onboarding.warn_invalid_rules();
    transcript_homes::warn_unusable_transcript_homes(config);
    Ok(())
}

pub fn agent_bot_names(config: &Config) -> std::collections::HashSet<String> {
    let mut provider_keys = std::collections::HashSet::new();
    let mut agent_ids = std::collections::HashSet::new();
    let mut concrete_channel_ids = std::collections::HashSet::new();
    let mut has_single_channel_agent = false;
    for agent in &config.agents {
        agent_ids.insert(agent.id.trim().to_ascii_lowercase());
        let mut targets = std::collections::HashSet::new();
        for (provider_key, channel) in agent.channels.iter() {
            if let Some(target) = channel.target() {
                targets.insert(target);
                provider_keys.insert(provider_key.to_ascii_lowercase());
            }
            if let Some(channel_id) = channel
                .channel_id()
                .and_then(|value| value.parse::<u64>().ok())
            {
                concrete_channel_ids.insert(channel_id);
            }
        }
        has_single_channel_agent |= targets.len() == 1;
    }

    config
        .discord
        .bots
        .iter()
        .filter_map(|(name, bot)| {
            let normalized_name = name.trim().to_ascii_lowercase();
            let normalized_provider = bot
                .provider
                .as_deref()
                .map(|value| value.trim().to_ascii_lowercase());
            if normalized_provider
                .as_deref()
                .and_then(crate::domain::provider::retired_provider_id)
                .is_some()
            {
                return None;
            }
            let normalized_agent = bot
                .agent
                .as_deref()
                .map(|value| value.trim().to_ascii_lowercase());
            let is_provider_named_bot = provider_keys.contains(&normalized_name);
            let is_runner_provider_bot = !config.cluster.runtime_profile.is_full()
                && normalized_provider.as_deref() == Some(normalized_name.as_str())
                && crate::domain::provider::ProviderKind::from_str(&normalized_name).is_some();
            let is_provider_alias =
                if has_single_channel_agent && !config.discord.channel_ai_switch.is_empty() {
                    DiscordConfig::PROVIDER_SLOTS.contains(&normalized_name.as_str())
                } else {
                    matches!(normalized_name.as_str(), "provider" | "provider_2")
                        && normalized_provider
                            .as_ref()
                            .is_some_and(|p| provider_keys.contains(p))
                };
            let has_explicit_agent = normalized_agent
                .as_deref()
                .is_some_and(|agent_id| agent_ids.contains(agent_id));
            let has_agent_channel_allowlist = bot
                .auth
                .allowed_channel_ids
                .as_ref()
                .is_some_and(|ids| ids.iter().any(|id| concrete_channel_ids.contains(id)));

            (is_provider_named_bot
                || is_runner_provider_bot
                || is_provider_alias
                || has_explicit_agent
                || has_agent_channel_allowlist)
                .then(|| name.clone())
        })
        .collect()
}

impl Config {
    pub fn registered_providers(
        &self,
    ) -> std::collections::HashSet<crate::domain::provider::ProviderKind> {
        agent_bot_names(self)
            .iter()
            .filter_map(|name| {
                self.discord.bots[name]
                    .provider
                    .as_deref()
                    .and_then(crate::domain::provider::ProviderKind::from_str)
                    .or_else(onboarding::catalog_default_provider)
            })
            .collect()
    }

    pub fn effective_default_provider(&self) -> Option<crate::domain::provider::ProviderKind> {
        let mut registered = self.registered_providers();
        registered.extend(self.discord.bots.values().filter_map(|bot| {
            crate::domain::provider::ProviderKind::from_str(bot.provider.as_deref()?)
        }));
        self.onboarding.effective_default_provider(registered)
    }
}

fn register_config_secrets(config: &Config) {
    if let Some(token) = config.server.auth_token.as_deref() {
        crate::utils::redact::register_known_secret(token);
    }
    if let Some(password) = config.database.password.as_deref() {
        crate::utils::redact::register_known_secret(password);
    }
    for bot in config.discord.bots.values() {
        if let Some(token) = bot.token.as_deref() {
            crate::utils::redact::register_known_secret(token);
        }
    }
    for server in config.mcp_servers.values() {
        if let Some(auth) = server.auth.as_ref()
            && let Some(env_var) = auth.token_env_var.as_deref()
            && let Ok(value) = std::env::var(env_var)
        {
            crate::utils::redact::register_known_secret(&value);
        }
    }
}

fn config_contains_file_secrets(config: &Config) -> bool {
    config.server.auth_token.is_some()
        || config.database.password.is_some()
        || config.discord.bots.values().any(|bot| {
            bot.token
                .as_deref()
                .is_some_and(|token| !token.trim().is_empty())
        })
}

fn audit_config_file_permissions_if_secret_bearing(path: &Path, config: &Config) {
    if config_contains_file_secrets(config) {
        crate::utils::secret_file::audit_or_harden_secret_file(path, "agentdesk-config");
    }
}

#[cfg(test)]
mod secret_bearing_config_file_tests {
    use super::*;

    #[test]
    fn save_and_load_harden_secret_bearing_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        let mut config = Config::default();
        config.database.password = Some("database-secret".to_string());

        save_to_path(&path, &config).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let saved_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(saved_mode, 0o600);

            let mut loose_permissions = std::fs::metadata(&path).unwrap().permissions();
            loose_permissions.set_mode(0o644);
            std::fs::set_permissions(&path, loose_permissions).unwrap();

            let loaded = load_from_path(&path).unwrap();
            assert_eq!(loaded.database.password.as_deref(), Some("database-secret"));

            let hardened_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(hardened_mode, 0o600);
        }

        #[cfg(not(unix))]
        {
            let loaded = load_from_path(&path).unwrap();
            assert_eq!(loaded.database.password.as_deref(), Some("database-secret"));
        }
    }

    #[test]
    #[cfg(unix)]
    fn load_from_path_hardens_secret_file_before_semantic_validation_error() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agentdesk.yaml");
        let mut config = Config::default();
        config.database.password = Some("database-secret".to_string());
        config
            .providers
            .entry("claude".to_string())
            .or_default()
            .runtime = Some("claude-e".to_string());
        save_to_path(&path, &config).unwrap();

        let mut loose_permissions = std::fs::metadata(&path).unwrap().permissions();
        loose_permissions.set_mode(0o644);
        std::fs::set_permissions(&path, loose_permissions).unwrap();

        let error = format!("{:#}", load_from_path(&path).unwrap_err());

        assert!(error.contains("runtime 'claude-e' was removed"));
        let hardened_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(hardened_mode, 0o600);
    }
}

pub fn load_graceful() -> Config {
    let path = resolved_config_path();
    let config = load_from_path(&path).unwrap_or_else(|error| {
        crate::config_live_reload::graceful_fallback_config(
            &path.display().to_string(),
            format!("{error:#}"),
        )
    });
    let _ = std::fs::create_dir_all(&config.data.dir);

    config
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_env;
#[cfg(any(test, feature = "test-support"))]
pub use test_env::{PinnedRuntimeHost, pin_runtime_host_for_test};
#[cfg(any(test, feature = "test-support"))]
pub use test_env::{TestEnvVarGuard, TestRuntimeRootGuard, set_agentdesk_root_for_test};
#[cfg(any(test, feature = "test-support"))]
pub use test_env::{shared_test_env_lock, test_env_lock};

#[cfg(test)]
mod shared_test_env_lock_tests {
    #[test]
    fn isolated_runtime_root_does_not_hold_the_shared_env_lock_and_restores_root() {
        if !super::test_env::runtime_root_process_isolated() {
            let _lock = super::test_env_lock::acquire_shared_test_env_lock();
            let thread = std::thread::current();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([thread.name().unwrap(), "--exact", "--test-threads=1"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"));
            return;
        }

        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        {
            let root = super::TestRuntimeRootGuard::new();
            assert_eq!(
                std::env::var_os("AGENTDESK_ROOT_DIR").as_deref(),
                Some(root.path().as_os_str())
            );
            let _lock = super::test_env_lock::acquire_shared_test_env_lock();
        }
        assert_eq!(std::env::var_os("AGENTDESK_ROOT_DIR"), previous);
    }

    #[test]
    fn acquire_shared_test_env_lock_panics_on_same_thread_reentry_before_deadlock() {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (start_tx, start_rx) = std::sync::mpsc::channel();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _lock = super::test_env_lock::acquire_shared_test_env_lock();
            ready_tx.send(()).expect("signal first lock acquisition");
            start_rx.recv().expect("start reentry proof");
            let reentry = std::panic::catch_unwind(|| {
                let _nested = super::test_env_lock::acquire_shared_test_env_lock();
            });
            tx.send(reentry.is_err()).expect("send reentry result");
        });

        ready_rx.recv().expect("first lock must be acquired");
        start_tx.send(()).expect("trigger same-thread reentry");
        let panicked = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("same-thread reentry must panic before waiting on the mutex");
        assert!(
            panicked,
            "same-thread reentry should fail before attempting the mutex lock"
        );
        handle.join().expect("reentry proof thread should finish");
    }
}

#[cfg(test)]
mod writer_channels_tests;
