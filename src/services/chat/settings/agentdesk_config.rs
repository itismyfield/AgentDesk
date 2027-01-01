use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use crate::domain::ids::ChannelId;

use super::DispatchProfile;
use super::settings::PeerAgentInfo;
use crate::config::config_path::load_agent_setup_config;
use crate::config::{AgentChannelConfig, AgentChannels, AgentDef, Config};
use crate::domain::provider::ProviderKind;
use crate::services::agent_identity::{identity_from_parts, identity_label};
use crate::services::channel_roles::config_projection::find_channel_binding;
use crate::utils::format::expand_tilde_string as expand_tilde;

#[derive(Clone, Debug)]
pub struct AgentDisplay {
    pub name: String,
    pub name_ko: Option<String>,
    pub avatar_emoji: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AgentSetupConfigInput {
    pub agent_id: String,
    pub provider: String,
    pub channel_id: String,
    pub prompt_file: String,
    pub workspace: String,
    pub display: Option<AgentDisplay>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentSetupConfigMutation {
    Created,
    Unchanged,
    Conflict(String),
}

fn new_agent(id: &str, provider: &str) -> AgentDef {
    AgentDef {
        id: id.to_string(),
        kind: None,
        name: id.to_string(),
        name_ko: None,
        provider: provider.to_string(),
        channels: AgentChannels::default(),
        peer_keywords: Vec::new(),
        peer_directory: true,
        link_previews: false,
        avatar_emoji: None,
        preferred_intake_node_labels: None,
        o_home: None,
        memory_group: None,
        claude: Default::default(),
    }
}

pub struct AgentDefinitionEdit {
    config: Config,
    path: PathBuf,
    index: usize,
}

impl AgentDefinitionEdit {
    pub fn existing(id: &str) -> Result<Option<Self>, String> {
        let (config, path) = Self::load()?;
        let index = config.agents.iter().position(|agent| agent.id == id);
        Ok(index.map(|index| Self {
            config,
            path,
            index,
        }))
    }

    pub fn created(id: &str) -> Result<Option<Self>, String> {
        let (mut config, path) = Self::load()?;
        if config.agents.iter().any(|agent| agent.id == id) {
            return Ok(None);
        }
        let index = config.agents.len();
        config.agents.push(new_agent(id, "claude"));
        Ok(Some(Self {
            config,
            path,
            index,
        }))
    }

    fn load() -> Result<(Config, PathBuf), String> {
        let root = crate::config::runtime_root().ok_or("runtime root is unavailable")?;
        load_agent_setup_config(&root).map(|(config, path, _)| (config, path))
    }

    pub fn agent(&mut self) -> &mut AgentDef {
        &mut self.config.agents[self.index]
    }

    pub fn rebind(
        &mut self,
        provider: Option<&str>,
        [id, alt, cc, cdx]: [Option<&str>; 4],
    ) -> Result<(), String> {
        let agent = self.agent();
        let previous = agent.provider.clone();
        if let Some(provider) = provider {
            let provider = ProviderKind::from_str(provider)
                .ok_or_else(|| format!("unsupported provider '{provider}'"))?;
            agent.provider = provider.as_str().to_string();
        }
        let kind = ProviderKind::from_str(&agent.provider);
        let primary = match &kind {
            Some(ProviderKind::Claude | ProviderKind::Codex) | None => "claude".to_string(),
            Some(provider) => provider.as_str().to_string(),
        };
        let mut wanted = std::collections::BTreeMap::new();
        for (key, value) in [
            (primary.as_str(), id),
            ("codex", alt),
            ("claude", cc),
            ("codex", cdx),
        ] {
            if let Some(value) = value.map(str::trim) {
                let slot = wanted.entry(key).or_insert(value);
                if !value.is_empty() {
                    *slot = value;
                }
            }
        }
        for (key, value) in wanted {
            let current = agent.channels.get(key);
            if value.is_empty() {
                if current.is_some() {
                    return Err(format!("the {key} channel cannot be cleared here"));
                }
                continue;
            }
            if current.and_then(AgentChannelConfig::target).as_deref() == Some(value) {
                continue;
            }
            let mut channel = current.cloned().unwrap_or_default();
            if value.parse::<u64>().is_ok() {
                channel.id = Some(value.to_string());
            } else {
                channel.id = None;
                channel.name = Some(value.to_string());
            }
            agent.channels.insert(key, channel);
        }
        let targets: HashSet<_> = (agent.channels.iter())
            .map(|(_, channel)| channel.target())
            .collect();
        let foreign = (agent.channels.iter())
            .find(|(key, channel)| effective_channel_provider(key, channel) != kind);
        if agent.provider != previous
            && targets.len() == 1
            && let Some((_, channel)) = foreign
        {
            let mut channel = channel.clone();
            channel.provider = channel.provider.and(Some(agent.provider.clone()));
            channel.model = None;
            channel.reasoning_effort = None;
            agent.channels = AgentChannels::default();
            agent.channels.insert(&agent.provider, channel);
        }
        Ok(())
    }

    pub fn remove(mut self) -> Result<(), String> {
        self.config.agents.remove(self.index);
        self.save()
    }

    pub fn save(self) -> Result<(), String> {
        let (_, _saving) =
            super::settings::lock_bot_settings().map_err(|error| error.to_string())?;
        let (mut current, path) = Self::load()?;
        if path != self.path {
            return Err("config path changed during agent edit".into());
        }
        let switched = current
            .agents
            .get(self.index)
            .zip(self.config.agents.get(self.index))
            .is_some_and(|(old, new)| old.id == new.id && old.provider != new.provider);
        current.agents = self.config.agents;
        crate::config::validate_config(&current)
            .and_then(|()| crate::config::save_to_path(&path, &current))
            .map_err(|error| format!("write config '{}': {error}", path.display()))?;
        if switched && crate::config_live_reload::current().is_some() {
            crate::config_live_reload::install(current);
        }
        Ok(())
    }
}

pub fn save_worktree_dirs(
    workspace: &str,
    dirs: BTreeMap<String, Option<String>>,
) -> Result<bool, String> {
    let (_, _saving) = super::settings::lock_bot_settings().map_err(|error| error.to_string())?;
    let (mut config, path) = AgentDefinitionEdit::load()?;
    let Some(saved) = config.workspaces.get_mut(workspace) else {
        return Ok(false);
    };
    for (node, dir) in dirs {
        match dir {
            Some(dir) => saved.worktree_dirs.insert(node, dir),
            None => saved.worktree_dirs.remove(&node),
        };
    }
    crate::config::validate_config(&config)
        .and_then(|()| crate::config::save_to_path(&path, &config))
        .map_err(|error| format!("write config '{}': {error}", path.display()))?;
    if crate::config_live_reload::current().is_some() {
        crate::config_live_reload::install(config);
    }
    Ok(true)
}

pub fn ensure_agent_setup_config(
    config: &mut Config,
    input: &AgentSetupConfigInput,
) -> AgentSetupConfigMutation {
    if let Some(existing) = config
        .agents
        .iter()
        .find(|agent| agent.id == input.agent_id)
    {
        if agent_setup_config_matches(existing, input) {
            return AgentSetupConfigMutation::Unchanged;
        }
        return AgentSetupConfigMutation::Conflict(format!(
            "agent '{}' already exists in agentdesk.yaml with different setup data",
            input.agent_id
        ));
    }

    let Some(provider) = ProviderKind::from_str(&input.provider) else {
        return AgentSetupConfigMutation::Conflict(format!(
            "unsupported provider '{}'",
            input.provider
        ));
    };

    let mut agent = new_agent(&input.agent_id, &input.provider);
    let channel = AgentChannelConfig {
        id: Some(input.channel_id.clone()),
        prompt_file: Some(input.prompt_file.clone()),
        workspace: Some(input.workspace.clone()),
        provider: Some(input.provider.clone()),
        ..AgentChannelConfig::default()
    };
    agent.channels.insert(&input.provider, channel);
    if let Ok(id) = input.channel_id.parse::<u64>() {
        for bot in config.discord.bots.values_mut() {
            let owner = bot.provider.as_deref().and_then(ProviderKind::from_str);
            if owner.as_ref() == Some(&provider)
                && let Some(ids) = &mut bot.auth.allowed_channel_ids
                && !ids.is_empty()
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
    }
    if let Some(display) = input.display.clone() {
        agent.name = display.name;
        agent.name_ko = display.name_ko;
        agent.avatar_emoji = display.avatar_emoji;
    }
    config.agents.push(agent);
    AgentSetupConfigMutation::Created
}

fn agent_setup_config_matches(agent: &AgentDef, input: &AgentSetupConfigInput) -> bool {
    let renamed = input.display.as_ref().is_some_and(|display| {
        (&display.name, &display.name_ko, &display.avatar_emoji)
            != (&agent.name, &agent.name_ko, &agent.avatar_emoji)
    });
    if renamed || agent.provider != input.provider {
        return false;
    }
    let channel = agent.channels.get(&input.provider);
    let Some(channel) = channel else {
        return false;
    };

    channel.channel_id().as_deref() == Some(input.channel_id.as_str())
        && channel.prompt_file().as_deref() == Some(input.prompt_file.as_str())
        && channel.workspace().as_deref() == Some(input.workspace.as_str())
        && channel.provider().as_deref() == Some(input.provider.as_str())
}

pub(super) fn load_agentdesk_config() -> Option<Config> {
    crate::config::runtime_config_optional()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedDiscordBotConfig {
    pub name: String,
    pub token: String,
    pub provider: Option<ProviderKind>,
    pub agent: Option<String>,
    pub auth: crate::config::DiscordBotAuthConfig,
    pub owner_id: Option<u64>,
}

pub(super) fn shared_prompt_fallback_path() -> Option<String> {
    let root = crate::config::runtime_root()?;
    let canonical = crate::runtime_layout::shared_prompt_path(&root);
    canonical
        .exists()
        .then(|| canonical.display().to_string())
        .or_else(|| {
            let legacy = crate::runtime_layout::config_dir(&root).join("_shared.md");
            legacy.exists().then(|| legacy.display().to_string())
        })
}

fn agent_display_name(agent: &crate::config::AgentDef) -> String {
    agent
        .name_ko
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| agent.name.clone())
}

pub use crate::services::channel_roles::config_projection::thread_inheritance_enabled;

fn effective_channel_provider(
    provider_key: &str,
    channel: &AgentChannelConfig,
) -> Option<ProviderKind> {
    let raw = channel
        .provider()
        .unwrap_or_else(|| provider_key.to_string());
    ProviderKind::from_str(&raw)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelWorktreeIsolationPolicy {
    pub non_main_provider_channel: bool,
    pub isolate_override: Option<bool>,
    pub(super) agent_provider: Option<ProviderKind>,
    pub(super) channel_provider: Option<ProviderKind>,
}

#[cfg(test)]
#[path = "../prompt/agentdesk_memory_tests.rs"]
mod memory_tests;

pub fn resolve_worktree_isolation_policy(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<ChannelWorktreeIsolationPolicy> {
    let config = load_agentdesk_config()?;
    let (agent, provider_key, channel) = find_channel_binding(&config, channel_id, channel_name)?;
    let agent_provider = ProviderKind::from_str(&agent.provider);
    let channel_provider = effective_channel_provider(provider_key, channel);
    Some(ChannelWorktreeIsolationPolicy {
        non_main_provider_channel: agent_provider.is_some()
            && channel_provider.is_some()
            && agent_provider != channel_provider,
        isolate_override: channel.isolate_override(),
        agent_provider,
        channel_provider,
    })
}

pub(crate) fn resolve_dispatch_profile(
    settings: &crate::services::channel_roles::SettingsChannel,
) -> Option<DispatchProfile> {
    let (channel_id, channel_name) = settings.key();
    let config = load_agentdesk_config()?;
    let (_agent, _provider_key, channel) = find_channel_binding(&config, channel_id, channel_name)?;
    match channel.dispatch_profile().as_deref() {
        Some("lite") => Some(DispatchProfile::Lite),
        Some("full") => Some(DispatchProfile::Full),
        _ => None,
    }
}

pub(super) fn load_shared_prompt_path() -> Option<String> {
    load_agentdesk_config()
        .and_then(|config| config.shared_prompt.as_deref().map(expand_tilde))
        .or_else(shared_prompt_fallback_path)
}

pub(super) fn load_discord_bot_configs() -> Vec<ResolvedDiscordBotConfig> {
    load_agentdesk_config()
        .as_ref()
        .map(resolve_discord_bot_configs)
        .unwrap_or_default()
}

pub(super) fn resolve_discord_bot_configs(config: &Config) -> Vec<ResolvedDiscordBotConfig> {
    let owner_id = config.discord.owner_id;
    let mut bots = config
        .discord
        .bots
        .iter()
        .filter_map(|(name, bot)| {
            let token = adk_runtime::credential::resolve_bot_token(name, bot.token.as_deref())?;
            Some(ResolvedDiscordBotConfig {
                name: name.clone(),
                token,
                provider: bot
                    .provider
                    .as_deref()
                    .and_then(crate::domain::provider::ProviderKind::from_str),
                agent: bot.agent.clone(),
                auth: bot.auth.clone(),
                owner_id,
            })
        })
        .collect::<Vec<_>>();
    bots.sort_by(|left, right| left.name.cmp(&right.name));
    bots
}

pub fn find_discord_bot_by_token(token: &str) -> Option<ResolvedDiscordBotConfig> {
    load_discord_bot_configs()
        .into_iter()
        .find(|bot| bot.token == token)
}

pub fn collect_agent_bot_names() -> HashSet<String> {
    load_agentdesk_config()
        .as_ref()
        .map(agent_bot_names)
        .unwrap_or_default()
}

pub fn agent_bot_names(config: &Config) -> HashSet<String> {
    let mut provider_keys = HashSet::new();
    let mut agent_ids = HashSet::new();
    let mut concrete_channel_ids = HashSet::new();
    let mut has_single_channel_agent = false;
    for agent in &config.agents {
        agent_ids.insert(agent.id.trim().to_ascii_lowercase());
        let mut targets = HashSet::new();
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
                && ProviderKind::from_str(&normalized_name).is_some();
            let is_provider_alias = if has_single_channel_agent
                && crate::db::agents::channel_switchable(&[], Some(config)) != Some(false)
            {
                crate::config::DiscordConfig::PROVIDER_SLOTS.contains(&normalized_name.as_str())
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

pub(super) fn load_peer_agents() -> Vec<PeerAgentInfo> {
    load_agentdesk_config()
        .map(|config| peer_agents_from_config(&config))
        .unwrap_or_default()
}

pub(super) fn peer_agents_from_config(config: &Config) -> Vec<PeerAgentInfo> {
    let mut peers = config
        .agents
        .iter()
        .filter(|agent| agent.peer_directory)
        .map(|agent| {
            let provider = ProviderKind::from_str(&agent.provider);
            let identity = identity_from_parts(
                &agent.id,
                agent_display_name(agent),
                provider
                    .clone()
                    .unwrap_or_else(|| ProviderKind::Unsupported(agent.provider.clone())),
                None,
                None,
            );
            PeerAgentInfo {
                role_id: agent.id.clone(),
                display_name: agent_display_name(agent),
                keywords: agent.peer_keywords.clone(),
                provider,
                identity_label: identity_label(&identity),
            }
        })
        .collect::<Vec<_>>();
    peers.sort_by(|left, right| left.role_id.cmp(&right.role_id));
    peers
}

#[cfg(any(test, feature = "test-support"))]
pub use crate::config::test_env::write_bindings_for_test;

#[cfg(test)]
#[path = "agentdesk_config/worktree_isolation_policy_tests"]
mod worktree_isolation_policy_tests {
    use std::fs;

    use crate::domain::ids::ChannelId;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn only_provider_slots_launch_for_a_bound_provider() {
        let mut config: Config = serde_json::from_value(serde_json::json!({
            "server": {},
            "discord": {"bots": {
                "provider": {"provider":"claude"},
                "provider_2": {"provider":"codex"},
                "provider_3": {"provider":"antigravity"},
                "command": {"provider":"claude"},
                "command_2": {"provider":"codex"},
                "announce": {"provider":"claude"},
                "notify": {"provider":"codex"}
            }},
            "agents": [{"id":"sample", "name":"Sample",
                "channels":{"claude":{"id":"100000000000000041"}, "codex":{"id":"100000000000000042"}}}]
        })).unwrap();
        assert_eq!(
            agent_bot_names(&config),
            HashSet::from(["provider".to_owned(), "provider_2".to_owned()])
        );
        config.agents.clear();
        assert!(agent_bot_names(&config).is_empty());
        for name in ["codex", "codxe"] {
            let bot = crate::config::BotConfig {
                provider: Some(name.to_owned()),
                ..Default::default()
            };
            config.discord.bots.insert(name.to_owned(), bot);
        }
        config.cluster.runtime_profile = crate::config::RuntimeProfile::Runner;
        assert_eq!(
            agent_bot_names(&config),
            HashSet::from(["codex".to_owned()])
        );
    }

    #[test]
    fn bindings_fixture_preserves_inherited_external_config_bytes() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let sentinel = outside.path().join("sentinel.yaml");
        fs::write(&sentinel, b"server: {}\n").unwrap();
        let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_CONFIG",
            &sentinel,
        );
        let env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let isolated =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        write_bindings_for_test(root.path(), serde_json::json!([]));
        let path = crate::runtime_layout::config_file_path(root.path());
        assert!(
            crate::config::config_path::load_config_file(&path)
                .unwrap()
                .is_some()
        );
        assert_eq!(fs::read(&sentinel).unwrap(), b"server: {}\n");
        drop(isolated);
        drop(env);
        assert_eq!(
            std::env::var_os("AGENTDESK_CONFIG").as_deref(),
            Some(sentinel.as_os_str())
        );
    }

    #[test]
    fn bindings_fixture_writes_canonical_legacy_and_explicit_paths_inside_root() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _isolated =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        for layout in ["canonical", "legacy", "explicit"] {
            let root = TempDir::new().unwrap();
            let path = match layout {
                "legacy" => root.path().join("agentdesk.yaml"),
                "explicit" => root.path().join("nested/fixture.yaml"),
                _ => crate::runtime_layout::config_file_path(root.path()),
            };
            let _config = (layout != "canonical").then(|| {
                crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                    "AGENTDESK_CONFIG",
                    &path,
                )
            });
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root.path(),
            );
            write_bindings_for_test(
                root.path(),
                serde_json::json!([{"id": "fixture", "name": "Fixture", "provider": "codex"}]),
            );
            assert_eq!(
                crate::config::config_path::config_path_in(root.path()),
                path
            );
            let config = crate::config::config_path::load_config_file(&path)
                .unwrap()
                .unwrap();
            assert_eq!(config.agents[0].id, "fixture");
        }
    }

    #[test]
    fn bindings_fixture_rejects_external_targets_before_any_write() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let base = TempDir::new().unwrap();
        let root = base.path().join("root");
        let outside = base.path().join("root-sibling");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("sentinel.yaml");
        fs::write(&sentinel, b"server: {}\n").unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            &root,
        );
        for target in [
            sentinel.clone(),
            outside.join("missing/nested/fixture.yaml"),
            root.join("../root-sibling/sentinel.yaml"),
        ] {
            let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_CONFIG",
                &target,
            );
            let result = std::panic::catch_unwind(|| {
                write_bindings_for_test(&root, serde_json::json!([]));
            });
            assert!(result.is_err(), "external test config write must fail");
            assert_eq!(fs::read(&sentinel).unwrap(), b"server: {}\n");
            assert!(!outside.join("missing").exists());
            assert!(!root.join("config").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn bindings_fixture_rejects_symlink_escapes_before_any_write() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let _isolated =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        for kind in ["directory", "file", "dangling"] {
            let root = TempDir::new().unwrap();
            let outside = TempDir::new().unwrap();
            let sentinel = outside.path().join("sentinel.yaml");
            fs::write(&sentinel, b"server: {}\n").unwrap();
            let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_ROOT_DIR",
                root.path(),
            );
            let path = crate::runtime_layout::config_file_path(root.path());
            if kind == "directory" {
                std::os::unix::fs::symlink(outside.path(), path.parent().unwrap()).unwrap();
            } else {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                let target = if kind == "file" {
                    sentinel.clone()
                } else {
                    outside.path().join("absent.yaml")
                };
                std::os::unix::fs::symlink(target, &path).unwrap();
            }
            let result = std::panic::catch_unwind(|| {
                write_bindings_for_test(root.path(), serde_json::json!([]));
            });
            assert!(result.is_err(), "test config symlink escape must fail");
            assert_eq!(fs::read(&sentinel).unwrap(), b"server: {}\n");
            assert!(!outside.path().join("absent.yaml").exists());
            assert!(!outside.path().join("agentdesk.yaml").exists());
        }
    }

    fn with_temp_root<F>(f: F)
    where
        F: FnOnce(&TempDir),
    {
        let _guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = TempDir::new().expect("temp home");
        let root = temp.path().join(".adk");
        fs::create_dir_all(&root).unwrap();
        let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            &root,
        );
        let _config =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        f(&temp);
    }

    fn write_agentdesk_yaml(dir: &std::path::Path, content: &str) {
        let settings_dir = dir.join(".adk").join("config");
        fs::create_dir_all(&settings_dir).unwrap();
        fs::write(settings_dir.join("agentdesk.yaml"), content).unwrap();
    }

    #[test]
    fn resolve_policy_compares_agent_provider_to_effective_channel_provider_by_default() {
        with_temp_root(|temp_home: &TempDir| {
            write_agentdesk_yaml(
                temp_home.path(),
                r#"
server:
  port: 8791
agents:
  - id: project-agentdesk
    name: "AgentDesk"
    provider: claude
    channels:
      codex:
        id: "100000000000000051"
        name: "adk-cdx"
"#,
            );

            let policy = resolve_worktree_isolation_policy(
                ChannelId::new(100000000000000051),
                Some("adk-cdx"),
            )
            .expect("policy");

            assert!(policy.non_main_provider_channel);
            assert_eq!(policy.agent_provider, Some(ProviderKind::Claude));
            assert_eq!(policy.channel_provider, Some(ProviderKind::Codex));
            assert_eq!(policy.isolate_override, None);
        });
    }

    #[test]
    fn resolve_policy_reads_channel_override_by_default() {
        with_temp_root(|temp_home: &TempDir| {
            write_agentdesk_yaml(
                temp_home.path(),
                r#"
server:
  port: 8791
agents:
  - id: project-agentdesk
    name: "AgentDesk"
    provider: claude
    channels:
      codex:
        id: "100000000000000051"
        name: "adk-cdx"
        isolate_override: false
"#,
            );

            let policy = resolve_worktree_isolation_policy(
                ChannelId::new(100000000000000051),
                Some("adk-cdx"),
            )
            .expect("policy");

            assert!(policy.non_main_provider_channel);
            assert_eq!(policy.isolate_override, Some(false));
            assert_eq!(
                resolve_worktree_isolation_policy(ChannelId::new(100000000000000051), None)
                    .and_then(|policy| policy.isolate_override),
                Some(false)
            );
        });
    }
}

#[cfg(test)]
#[path = "agentdesk_config_snapshot_tests.rs"]
mod snapshot_tests;
