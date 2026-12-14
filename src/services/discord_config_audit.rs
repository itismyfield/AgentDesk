use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use adk_runtime::credential::resolved_config_bot_name;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{AgentChannel, AgentDef, BotConfig, Config};
use crate::runtime_layout;

use crate::domain::tool_text::normalize_allowed_tools;
use crate::services::discord::internal_api;
use crate::services::discord::runtime_store::atomic_write;
use crate::utils::discord::discord_token_hash;

mod bot_settings;
mod db_agents;
mod legacy_bot;
use bot_settings::*;
use db_agents::*;
use legacy_bot::*;

const CONFIG_AUDIT_KV_KEY: &str = "config_audit_report";

#[derive(Debug, Clone)]
pub struct LoadedRuntimeConfig {
    pub config: Config,
    pub path: PathBuf,
    pub existed: bool,
}

#[derive(Debug, Clone)]
pub struct AuditRunOutcome {
    pub config: Config,
    pub report: ConfigAuditReport,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ConfigAuditSources {
    pub yaml_path: String,
    pub yaml_present: bool,
    pub bot_settings_path: Option<String>,
    pub bot_settings_present: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ConfigAuditDbSummary {
    pub missing_agents: Vec<String>,
    pub extra_agents: Vec<String>,
    pub mismatched_agents: Vec<String>,
    pub synced_agents: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ConfigAuditReport {
    pub generated_at: String,
    pub status: String,
    pub dry_run: bool,
    pub warnings_count: usize,
    pub warnings: Vec<String>,
    pub actions: Vec<String>,
    pub sources: ConfigAuditSources,
    #[serde(rename = "db")]
    pub storage: ConfigAuditDbSummary,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ComparableAgent {
    id: String,
    provider: String,
    discord_channel_id: Option<String>,
    discord_channel_alt: Option<String>,
    discord_channel_cc: Option<String>,
    discord_channel_cdx: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DbAgentDrift {
    storage: ConfigAuditDbSummary,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct LegacyBotEntry {
    hash_key: String,
    token: Option<String>,
    provider: Option<String>,
    agent: Option<String>,
    allowed_tools: Option<Vec<String>>,
    allowed_channel_ids: Option<Vec<u64>>,
    owner_user_id: Option<u64>,
    allowed_user_ids: Option<Vec<u64>>,
    allow_all_users: Option<bool>,
    allowed_bot_ids: Option<Vec<u64>>,
    channel_model_overrides: BTreeMap<String, String>,
    channel_fast_modes: BTreeMap<String, bool>,
    channel_fast_mode_reset_pending: BTreeSet<String>,
    channel_codex_goals: BTreeMap<String, bool>,
    channel_codex_goals_reset_pending: BTreeSet<String>,
    channel_relaunch_pending: BTreeSet<String>,
    channel_effort_levels: BTreeMap<String, String>,
}

impl ConfigAuditReport {
    fn finalize(&mut self) {
        self.warnings.sort();
        self.warnings.dedup();
        self.actions.sort();
        self.actions.dedup();
        self.warnings_count = self.warnings.len();
        self.status = if self.warnings.is_empty() {
            "ok".to_string()
        } else {
            "warn".to_string()
        };
    }
}

impl LegacyBotEntry {
    fn has_migratable_fields(&self) -> bool {
        self.provider.is_some()
            || self.agent.is_some()
            || self.allowed_tools.is_some()
            || self.allowed_channel_ids.is_some()
            || self.owner_user_id.is_some()
            || self.allowed_user_ids.is_some()
            || self.allow_all_users.is_some()
            || self.allowed_bot_ids.is_some()
    }
}

pub fn load_runtime_config(root: &Path) -> Result<LoadedRuntimeConfig, String> {
    let path = crate::config::config_path::config_path_in(root);
    let loaded = crate::config::config_path::load_config_file(&path)
        .map_err(|err| format!("Failed to load config '{}': {err:#}", path.display()))?;
    let existed = loaded.is_some();
    let config = loaded.unwrap_or_default();

    Ok(LoadedRuntimeConfig {
        config,
        path,
        existed,
    })
}

/// An explicit audit validates TUI host coverage before reconciling configuration.
pub fn audit_runtime_config(
    root: &Path,
    loaded: LoadedRuntimeConfig,
    dry_run: bool,
) -> Result<AuditRunOutcome, String> {
    crate::config::session_hosts::audit_tui_hosts(&loaded.config)
        .map_err(|err| format!("Invalid config '{}': {err:#}", loaded.path.display()))?;
    audit_and_reconcile_config_only(root, loaded.config, loaded.path, loaded.existed, dry_run)
}

pub fn audit_and_reconcile_config_only(
    root: &Path,
    config: Config,
    yaml_path: PathBuf,
    yaml_present: bool,
    dry_run: bool,
) -> Result<AuditRunOutcome, String> {
    let mut audit = prepare_audit(root, config, yaml_path, yaml_present, dry_run)?;
    audit_db_agents(&audit.config, &mut audit.report);
    Ok(finish_audit(audit))
}

pub async fn audit_and_reconcile_config_with_pool(
    root: &Path,
    loaded: LoadedRuntimeConfig,
    dry_run: bool,
    pool: &sqlx::PgPool,
) -> Result<AuditRunOutcome, String> {
    let mut audit = prepare_audit(root, loaded.config, loaded.path, loaded.existed, dry_run)?;
    audit_with_pool(&mut audit, pool).await;
    Ok(finish_audit(audit))
}

fn prepare_audit(
    root: &Path,
    mut config: Config,
    yaml_path: PathBuf,
    yaml_present: bool,
    dry_run: bool,
) -> Result<AuditRunOutcome, String> {
    let bot_settings_path = runtime_layout::config_dir(root).join("bot_settings.json");
    let mut report = ConfigAuditReport {
        generated_at: chrono::Utc::now().to_rfc3339(),
        dry_run,
        sources: ConfigAuditSources {
            yaml_path: yaml_path.display().to_string(),
            yaml_present,
            bot_settings_path: Some(bot_settings_path.display().to_string()),
            bot_settings_present: bot_settings_path.is_file(),
        },
        ..ConfigAuditReport::default()
    };

    let config_changed = audit_bot_settings(root, &mut config, dry_run, &mut report);
    if config_changed && !dry_run {
        write_runtime_config(root, &config)?;
    }

    Ok(AuditRunOutcome { config, report })
}

fn finish_audit(audit: AuditRunOutcome) -> AuditRunOutcome {
    let AuditRunOutcome { config, mut report } = audit;
    report.finalize();

    for warning in &report.warnings {
        tracing::warn!("[config-audit] {warning}");
    }
    for action in &report.actions {
        tracing::info!("[config-audit] {action}");
    }

    if !report.dry_run {
        persist_report(&config, &report);
    }

    AuditRunOutcome { config, report }
}

fn direct_api_context_unavailable(error: &str) -> bool {
    error.contains("direct runtime API context is unavailable")
        || error.contains("direct runtime pg context is unavailable")
}

fn persist_report_pg(config: &Config, rendered: &str) -> bool {
    let config = config.clone();
    let rendered = rendered.to_string();
    crate::utils::async_bridge::block_on_result(
        async move {
            let Some(pool) = crate::db::postgres::connect(&config).await? else {
                return Ok(false);
            };
            sqlx::query(
                "INSERT INTO kv_meta (key, value)
                 VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE
                     SET value = EXCLUDED.value",
            )
            .bind(CONFIG_AUDIT_KV_KEY)
            .bind(&rendered)
            .execute(&pool)
            .await
            .map_err(|error| format!("persist config audit report to pg: {error}"))?;
            Ok(true)
        },
        |message| message,
    )
    .unwrap_or(false)
}

fn persist_report(config: &Config, report: &ConfigAuditReport) {
    let Ok(rendered) = serde_json::to_string(report) else {
        return;
    };

    match internal_api::set_kv_value(CONFIG_AUDIT_KV_KEY, &rendered) {
        Ok(()) => return,
        Err(error) if !direct_api_context_unavailable(&error) => return,
        Err(_) => {}
    }

    if !persist_report_pg(config, &rendered) {
        tracing::warn!(
            "[config-audit] PostgreSQL unavailable; config audit report was not persisted"
        );
    }
}

impl DbAgentDrift {
    fn without_warnings(self) -> Self {
        Self {
            warnings: Vec::new(),
            ..self
        }
    }
}

fn write_runtime_config(root: &Path, config: &Config) -> Result<(), String> {
    let path = crate::config::config_path::config_path_in(root);
    crate::config::save_to_path(&path, config)
        .map_err(|err| format!("Failed to write config '{}': {err}", path.display()))
}

fn compare_comparable_agents(left: &ComparableAgent, right: &ComparableAgent) -> Vec<&'static str> {
    let mut differing_fields = Vec::new();
    if normalize_provider(Some(left.provider.as_str()))
        != normalize_provider(Some(right.provider.as_str()))
    {
        differing_fields.push("provider");
    }
    if left.discord_channel_id != right.discord_channel_id {
        differing_fields.push("discord_channel_id");
    }
    if left.discord_channel_alt != right.discord_channel_alt {
        differing_fields.push("discord_channel_alt");
    }
    if left.discord_channel_cc != right.discord_channel_cc {
        differing_fields.push("discord_channel_cc");
    }
    if left.discord_channel_cdx != right.discord_channel_cdx {
        differing_fields.push("discord_channel_cdx");
    }
    differing_fields
}

impl ComparableAgent {
    fn from_yaml(agent: &AgentDef) -> Self {
        let discord_channel_cc = agent.channels.get("claude").and_then(AgentChannel::target);
        let discord_channel_cdx = agent.channels.get("codex").and_then(AgentChannel::target);
        let provider_primary =
            match crate::services::provider::ProviderKind::from_str(&agent.provider) {
                Some(crate::services::provider::ProviderKind::Claude)
                | Some(crate::services::provider::ProviderKind::Codex)
                | None => None,
                Some(_) => agent
                    .channels
                    .get(&agent.provider)
                    .and_then(AgentChannel::target),
            };

        Self {
            id: agent.id.clone(),
            provider: normalize_provider(Some(agent.provider.as_str()))
                .unwrap_or_else(|| "claude".to_string()),
            discord_channel_id: provider_primary.or_else(|| discord_channel_cc.clone()),
            discord_channel_alt: discord_channel_cdx.clone(),
            discord_channel_cc,
            discord_channel_cdx,
        }
    }
}

fn normalize_provider(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(crate::services::provider::ProviderKind::from_str)
        .map(|provider| provider.as_str().to_string())
}

fn normalize_optional_string(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn dry_run_action_prefix(dry_run: bool) -> &'static str {
    if dry_run { "would migrate" } else { "migrated" }
}

#[cfg(test)]
mod db_agent_drift_tests {
    use super::*;
    use crate::config::AgentChannels;

    fn agent(id: &str, provider: &str, cc: Option<&str>, cdx: Option<&str>) -> ComparableAgent {
        ComparableAgent {
            id: id.to_string(),
            provider: provider.to_string(),
            discord_channel_id: cc.map(str::to_string),
            discord_channel_alt: cdx.map(str::to_string),
            discord_channel_cc: cc.map(str::to_string),
            discord_channel_cdx: cdx.map(str::to_string),
        }
    }

    fn agent_with_primary(
        id: &str,
        provider: &str,
        primary: Option<&str>,
        cc: Option<&str>,
        cdx: Option<&str>,
    ) -> ComparableAgent {
        ComparableAgent {
            id: id.to_string(),
            provider: provider.to_string(),
            discord_channel_id: primary.map(str::to_string),
            discord_channel_alt: cdx.map(str::to_string),
            discord_channel_cc: cc.map(str::to_string),
            discord_channel_cdx: cdx.map(str::to_string),
        }
    }
    fn yaml_agent_with_provider_channel(provider: &str, provider_channel: &str) -> AgentDef {
        AgentDef {
            id: provider.to_string(),
            name: provider.to_string(),
            name_ko: None,
            provider: provider.to_string(),
            channels: {
                let mut channels = AgentChannels::new()
                    .with("claude", AgentChannel::from("claude-channel"))
                    .with("codex", AgentChannel::from("codex-channel"));
                if !matches!(provider, "claude" | "codex") {
                    channels.insert(provider, AgentChannel::from(provider_channel));
                }
                channels
            },
            peer_keywords: Vec::new(),
            peer_directory: true,
            keywords: Vec::new(),
            department: None,
            avatar_emoji: None,
            preferred_intake_node_labels: None,
            memory_group: None,
            claude: Default::default(),
        }
    }

    #[test]
    fn expired_roster_deadline_returns_a_completed_audit_warning() {
        let root = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.database.enabled = true;
        let _deadline =
            crate::utils::bridge_deadline::ScopedBridgeDeadline::install(std::time::Instant::now());
        let outcome = audit_and_reconcile_config_only(
            root.path(),
            config,
            runtime_layout::config_file_path(root.path()),
            true,
            true,
        )
        .expect("a roster deadline must not abort the config audit");
        assert!(outcome.config.database.enabled);
        assert_eq!(outcome.report.status, "warn");
        assert_eq!(outcome.report.storage.synced_agents, None);
        assert_eq!(outcome.report.warnings_count, 1);
        assert_eq!(
            outcome.report.warnings,
            [
                "Failed to load agents from PostgreSQL during config audit: bridge deadline passed before async bridge started; legacy fallback disabled"
            ]
        );
    }

    #[tokio::test]
    async fn config_audit_roster_reuses_one_pool_pg() {
        use crate::config::ClusterRole;
        use crate::db::test_postgres_db::TestPostgresDb;

        let db = TestPostgresDb::create().await;
        let observer = db.connect_and_migrate().await;
        let original = yaml_agent_with_provider_channel("claude", "");
        crate::db::postgres::sync_agents_from_config_pg(&observer, &[original])
            .await
            .unwrap();
        let roster = || async {
            crate::db::agents::load_all_agent_channel_bindings_pg(&observer)
                .await
                .unwrap()
                .into_keys()
                .collect::<Vec<_>>()
        };
        let mut config = Config::default();
        config.cluster.enabled = true;
        config.agents = vec![yaml_agent_with_provider_channel("codex", "")];
        for (enabled, role, yaml, dry_run) in [
            (false, ClusterRole::Hub, true, false),
            (true, ClusterRole::Hub, true, true),
            (true, ClusterRole::Hub, false, false),
            (true, ClusterRole::Runner, true, false),
            (true, ClusterRole::Hub, true, false),
        ] {
            config.database.enabled = enabled;
            config.cluster.role = role;
            let mut report = ConfigAuditReport {
                sources: ConfigAuditSources {
                    yaml_present: yaml,
                    ..Default::default()
                },
                dry_run,
                ..Default::default()
            };
            let requests = std::cell::Cell::new(0);
            audit_db_agents_with(&config, &mut report, None, || async {
                requests.set(requests.get() + 1);
                if requests.get() != 1 {
                    return Err("second audit pool requested".to_owned());
                }
                sqlx::PgPool::connect(&db.database_url)
                    .await
                    .map(Some)
                    .map_err(|error| error.to_string())
            })
            .await;
            assert_eq!(requests.get(), usize::from(enabled), "{report:?}");
            if enabled && role == ClusterRole::Hub && yaml && !dry_run {
                assert_eq!(roster().await, ["codex"]);
                assert_eq!(
                    report.storage,
                    ConfigAuditDbSummary {
                        synced_agents: Some(1),
                        ..Default::default()
                    }
                );
                assert!(report.warnings.is_empty(), "{report:?}");
            } else {
                assert_eq!(roster().await, ["claude"]);
                assert_eq!(report.storage.synced_agents, None);
                if enabled {
                    assert_eq!(report.storage.missing_agents, ["codex"]);
                    assert_eq!(report.storage.extra_agents.len(), usize::from(yaml));
                } else {
                    assert!(report.actions.iter().any(|a| a.contains("not enabled")));
                }
                assert_eq!(!report.warnings.is_empty(), dry_run);
            }
        }
        observer.close().await;
        db.drop().await;
    }

    #[test]
    fn db_agent_drift_reports_mismatch_before_sync() {
        let yaml_agents = BTreeMap::from([(
            "chef-goat".to_string(),
            agent("chef-goat", "claude", Some("1503373026060800081"), None),
        )]);
        let db_agents = BTreeMap::from([(
            "chef-goat".to_string(),
            agent("chef-goat", "claude", Some("old-channel"), None),
        )]);

        let drift = compute_db_agent_drift(&yaml_agents, &db_agents, true);

        assert_eq!(
            drift.storage.mismatched_agents,
            vec!["chef-goat".to_string()]
        );
        assert_eq!(drift.warnings.len(), 1);
        assert!(
            drift.warnings[0].contains("discord_channel_id, discord_channel_cc"),
            "warning should name the differing channel fields: {:?}",
            drift.warnings
        );
    }

    #[test]
    fn post_sync_clean_drift_does_not_persist_pre_sync_warning() {
        let yaml_agents = BTreeMap::from([(
            "chef-goat".to_string(),
            agent("chef-goat", "claude", Some("1503373026060800081"), None),
        )]);
        let pre_sync_agents = BTreeMap::from([(
            "chef-goat".to_string(),
            agent("chef-goat", "claude", Some("old-channel"), None),
        )]);
        let post_sync_agents = yaml_agents.clone();
        let pre_sync_drift = compute_db_agent_drift(&yaml_agents, &pre_sync_agents, true);
        assert!(
            !pre_sync_drift.warnings.is_empty(),
            "precondition: initial DB state must have drift"
        );

        let post_sync_drift = compute_db_agent_drift(&yaml_agents, &post_sync_agents, true);
        let mut report = ConfigAuditReport::default();
        report.storage.synced_agents = Some(1);
        apply_db_agent_drift(&mut report, post_sync_drift);
        report.finalize();

        assert_eq!(report.status, "ok");
        assert!(report.warnings.is_empty());
        assert!(report.storage.mismatched_agents.is_empty());
        assert_eq!(report.storage.synced_agents, Some(1));
    }

    #[test]
    fn provider_specific_primary_channel_matches_post_sync_db_shape() {
        let yaml_agent = yaml_agent_with_provider_channel("antigravity", "antigravity-channel");
        let yaml_agents = BTreeMap::from([(
            "antigravity".to_string(),
            ComparableAgent::from_yaml(&yaml_agent),
        )]);
        let post_sync_agents = BTreeMap::from([(
            "antigravity".to_string(),
            agent_with_primary(
                "antigravity",
                "antigravity",
                Some("antigravity-channel"),
                Some("claude-channel"),
                Some("codex-channel"),
            ),
        )]);

        let drift = compute_db_agent_drift(&yaml_agents, &post_sync_agents, true);

        assert!(
            drift.storage.mismatched_agents.is_empty(),
            "provider-specific channel should not remain drift after DB sync: {:?}",
            drift
        );
        assert!(drift.warnings.is_empty());
    }

    #[test]
    fn post_sync_verification_failure_keeps_storage_without_stale_advisory() {
        let pre_sync_drift = DbAgentDrift {
            storage: ConfigAuditDbSummary {
                mismatched_agents: vec!["chef-goat".to_string()],
                ..ConfigAuditDbSummary::default()
            },
            warnings: vec![
                "DB agent 'chef-goat' differs from agentdesk.yaml on discord_channel_id, discord_channel_cc; agentdesk.yaml wins"
                    .to_string(),
            ],
        };
        let mut report = ConfigAuditReport::default();
        report.storage.synced_agents = Some(1);
        apply_db_agent_drift(&mut report, pre_sync_drift.without_warnings());
        report
            .warnings
            .push("Failed to verify PostgreSQL agents after config sync: boom".to_string());
        report.finalize();

        assert_eq!(report.status, "warn");
        assert_eq!(
            report.storage.mismatched_agents,
            vec!["chef-goat".to_string()]
        );
        assert_eq!(report.storage.synced_agents, Some(1));
        assert_eq!(
            report.warnings,
            vec!["Failed to verify PostgreSQL agents after config sync: boom".to_string()]
        );
    }
}

#[cfg(test)]
mod config_secret_write_tests {
    use super::*;
    use crate::config::disk_write::test_support::*;

    #[test]
    fn session_hosts_default_and_tmux_exceptions_apply_at_boot_and_config_audit() {
        use crate::config::session_hosts::BootSessionHosts;

        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let path = crate::runtime_layout::config_file_path(root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let endpoint = |node| {
            serde_json::json!({
                "execution_node": node, "socket_path": root.join("herdr.sock"),
                "herdr_home": root, "herdr_session": "agentdesk"
            })
        };
        let config = serde_json::json!({
            "server": {}, "data": {"dir": root.join("data")},
            "agents": [{"id": "hosts-fixture", "name": "Hosts fixture", "channels": {
                "claude": {"id": "41", "runtime": "tui"},
                "codex": {"id": "42", "runtime": "tui"},
                "gemini": {"id": "43"},
                "claude_pipe": {"id": "44", "provider": "claude", "tui_hosting": false}
            }}],
            "session_hosts": {"herdr": {"endpoints": {
                "local": endpoint("mac-mini"), "pinned": endpoint("mac-book")
            }}}
        });
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let load = |default, explicit, tmux| {
            let mut config = config.clone();
            let hosts = &mut config["session_hosts"];
            hosts["herdr"]["default_endpoint"] = serde_json::json!(default);
            hosts["herdr"]["channels"] = serde_json::json!(explicit);
            hosts["tmux_channels"] = serde_json::json!(tmux);
            std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
            load_runtime_config(root)
        };
        let pinned = BTreeMap::from([("42", "pinned")]);
        for (default, explicit, tmux, expected, missing) in [
            (
                Some("local"),
                BTreeMap::new(),
                vec![],
                [Some("local"), Some("local")],
                false,
            ),
            (
                Some("local"),
                pinned.clone(),
                vec!["41"],
                [None, Some("pinned")],
                false,
            ),
            (
                None,
                pinned.clone(),
                vec!["41"],
                [None, Some("pinned")],
                false,
            ),
            (None, pinned, vec![], [None, Some("pinned")], true),
        ] {
            let loaded = load(default, explicit, tmux).unwrap();
            let boot = BootSessionHosts::from_config(&loaded.config).unwrap();
            let endpoint = |id| {
                boot.herdr_endpoint(id)
                    .map(|endpoint| endpoint.key.as_str())
            };
            assert_eq!([endpoint(41), endpoint(42)], expected);
            assert_eq!([endpoint(43), endpoint(44)], [None; 2]);
            let audited = audit_runtime_config(root, loaded, true);
            if missing {
                let error = audited.unwrap_err();
                assert!(error.contains("default_endpoint is required for unassigned Claude or Codex TUI channels: {41}"), "{error}");
            } else {
                assert!(audited.unwrap().report.dry_run);
            }
        }
        for (default, explicit, tmux, message) in [
            (
                Some("unknown"),
                BTreeMap::new(),
                vec![],
                "names unknown endpoint",
            ),
            (
                None,
                BTreeMap::from([("41", "local")]),
                vec!["041"],
                "is listed in both",
            ),
        ] {
            let error = load(default, explicit, tmux).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn runtime_config_write_keeps_disk_secrets() {
        let root = tempfile::tempdir().unwrap();
        let path = runtime_layout::config_file_path(root.path());
        write_secret_config(&path, "");
        let mut loaded = load_runtime_config(root.path()).unwrap();
        loaded.config.discord.owner_id = Some(123_456_789_012_345_678);

        write_runtime_config(root.path(), &loaded.config).unwrap();

        assert_secrets_on_disk(&path);
        let saved = crate::config::load_from_path(&path).unwrap();
        assert_eq!(saved.discord.owner_id, Some(123_456_789_012_345_678));
    }
}

#[cfg(test)]
mod role_map_retirement_tests {
    use super::*;

    #[test]
    fn audit_report_omits_retired_role_map_sources() {
        let report = serde_json::to_value(ConfigAuditReport::default()).unwrap();
        assert!(report["sources"].get("role_map_path").is_none());
        assert!(report["sources"].get("role_map_present").is_none());
        assert!(report["sources"].get("bot_settings_path").is_some());
    }
}
