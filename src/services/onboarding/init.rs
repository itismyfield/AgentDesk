use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use crate::config::{BotConfig, Config, DatabaseConfig, session_hosts::configure_onboarding_core};
use crate::domain::host_observation::HostKind;
use crate::services::provider::ProviderKind;
use crate::services::session_host::registry::onboarding_core;
use crate::utils::discord::parse_owner_id;
use crate::utils::secret_file::{
    audit_or_harden_secret_file, write_secret_file, write_secret_file_preserving_parent_mode,
};

pub fn has_existing_configuration(root: &Path) -> bool {
    onboarding_config_path(root).exists() || crate::runtime_layout::org_schema_path(root).exists()
}

pub fn database_defaults(root: &Path) -> DatabaseConfig {
    load_onboarding_config(&onboarding_config_path(root))
        .unwrap_or_default()
        .database
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingAgentKind {
    General,
    Secretary,
}

impl OnboardingAgentKind {
    pub(super) fn configured(self) -> Option<crate::config::AgentKind> {
        match self {
            Self::General => None,
            Self::Secretary => Some(crate::config::AgentKind::Secretary),
        }
    }
}

pub struct InitChannel {
    pub id: String,
    pub name: String,
    pub role: String,
}

pub struct PrimaryBot<'a> {
    pub guild_id: &'a str,
    pub token: &'a str,
    pub provider: &'a str,
    pub owner_id: Option<&'a str>,
    pub engine: Option<HostKind>,
}

impl PrimaryBot<'_> {
    pub(super) fn apply<'c>(&self, config: &'c mut Config) -> Result<&'c mut BotConfig, String> {
        config.discord.guild_id = Some(self.guild_id.trim().to_string());
        config.discord.owner_id = parse_owner_id(self.owner_id)?;
        Ok(config
            .discord
            .upsert_provider_bot(false, self.token, self.provider))
    }

    pub fn write_artifacts(
        &self,
        root: &Path,
        channels: &[InitChannel],
        role_kinds: &BTreeMap<String, Option<OnboardingAgentKind>>,
        org_name: &str,
        database: &DatabaseConfig,
        reconfigure: bool,
    ) -> Result<(PathBuf, PathBuf, Option<PathBuf>), String> {
        parse_owner_id(self.owner_id)?;
        fs::create_dir_all(root)
            .map_err(|e| format!("Failed to create directory {}: {e}", root.display()))?;
        crate::runtime_layout::ensure_runtime_layout(root)
            .map_err(|e| format!("Failed to prepare runtime layout {}: {e}", root.display()))?;
        let org = crate::runtime_layout::org_schema_path(root);
        let existing = if reconfigure && org.exists() {
            fs::read_to_string(&org)
                .map_err(|e| format!("Failed to read {}: {e}", org.display()))?
        } else {
            serde_yaml::to_string(&serde_json::json!({
                "version": 1,
                "name": org_name,
                "prompts_root": "config",
                "skills_root": "skills",
                "agents": {},
                "channels": { "by_id": {} }
            }))
            .map_err(|e| e.to_string())?
        };
        let yaml = merge_org_channels(&existing, channels)?;
        let config = self.write_config(root, channels, role_kinds, database, reconfigure)?;
        write_with_backup(&org, &yaml, reconfigure)
            .map_err(|e| format!("Failed to write {}: {e}", org.display()))?;

        let compose = if database.enabled {
            let path = root.join("docker-compose.postgres.yml");
            Artifact::Compose
                .write(&path, &postgres_compose_yaml(database), reconfigure)
                .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
            Some(path)
        } else {
            None
        };
        Ok((org, config, compose))
    }

    pub fn write_config(
        &self,
        root: &Path,
        channels: &[InitChannel],
        role_kinds: &BTreeMap<String, Option<OnboardingAgentKind>>,
        database: &DatabaseConfig,
        reconfigure: bool,
    ) -> Result<PathBuf, String> {
        let path = onboarding_config_path(root);
        let mut config = load_onboarding_config(&path)?;
        let existing = crate::config::session_hosts::tui_channels(&config);
        let mut allowed = Vec::with_capacity(channels.len());
        for channel in channels {
            crate::utils::input_validation::validate_agent_id(&channel.role)?;
            let id = channel
                .id
                .parse::<std::num::NonZeroU64>()
                .map_err(|_| format!("invalid channel id '{}'", channel.id))?
                .get();
            allowed.push(id);
            if let Some((agent, _, _)) =
                crate::services::channel_roles::config_projection::find_channel_binding(
                    &config,
                    poise::serenity_prelude::ChannelId::new(id),
                    Some(&channel.name),
                )
                && agent.id != channel.role
            {
                return Err(format!(
                    "channel {} is already bound to role '{}', not '{}'",
                    channel.id, agent.id, channel.role
                ));
            }
        }
        self.apply(&mut config)?.auth.allowed_channel_ids =
            (!allowed.is_empty()).then_some(allowed);
        config.database = database.clone();
        for (role, kind) in role_kinds {
            onboarding_agent(&mut config, role, self.provider, *kind)?;
        }
        for InitChannel { id, name, role } in channels {
            let agent = onboarding_agent(&mut config, role, self.provider, None)?;
            let bound = (agent.channels.get(self.provider)).and_then(|channel| channel.id.as_ref());
            if !channels.iter().any(|c| c.id != *id && bound == Some(&c.id)) {
                let channel = onboarding_channel(root, agent, self.provider, id, name)?;
                agent.channels.insert(self.provider, channel);
            }
            if ProviderKind::from_str(self.provider) == Some(ProviderKind::Antigravity) {
                connect_agy_channel(&mut config, id);
            }
        }
        let chosen = (self.engine, &existing);
        if configure_onboarding_core(&mut config, self.provider, chosen, onboarding_core).is_none()
        {
            eprintln!("Claude/Codex 턴을 받으려면 hc 또는 rex와 그 기본 소켓을 하나 정해 주세요.");
        }
        let rendered = crate::config::render_config_for_path(&path, &config)
            .map_err(|e| format!("Failed to render config {}: {e:#}", path.display()))?;
        Artifact::Secret
            .write(&path, &rendered, reconfigure)
            .map_err(|e| format!("Failed to write config {}: {e}", path.display()))?;

        Ok(path)
    }
}

pub(super) fn onboarding_agent_index(
    config: &Config,
    id: &str,
    choice: Option<OnboardingAgentKind>,
) -> Result<Option<usize>, String> {
    let mut matches = config
        .agents
        .iter()
        .enumerate()
        .filter(|(_, agent)| agent.id == id);
    let first = matches.next().map(|(index, _)| index);
    if choice.is_some() && matches.next().is_some() {
        return Err(format!("cannot set kind for ambiguous agent id '{id}'"));
    }
    Ok(first)
}

pub(super) fn onboarding_agent<'a>(
    config: &'a mut Config,
    id: &str,
    provider: &str,
    choice: Option<OnboardingAgentKind>,
) -> Result<&'a mut crate::config::AgentDef, String> {
    let index = onboarding_agent_index(config, id, choice)?.unwrap_or_else(|| {
        config.agents.push(crate::config::AgentDef {
            id: id.to_string(),
            kind: None,
            name: id.to_string(),
            name_ko: None,
            provider: provider.to_string(),
            channels: crate::config::AgentChannels::default(),
            peer_keywords: Vec::new(),
            peer_directory: true,
            link_previews: false,
            avatar_emoji: None,
            preferred_intake_node_labels: None,
            o_home: None,
            memory_group: None,
            claude: Default::default(),
        });
        config.agents.len() - 1
    });
    let agent = &mut config.agents[index];
    if let Some(kind) = choice {
        agent.kind = kind.configured();
    }
    Ok(agent)
}

fn push_channel_alias(config: &mut crate::config::AgentChannelConfig, alias: String) {
    let trimmed = alias.trim();
    if trimmed.is_empty() || config.name.as_deref() == Some(trimmed) {
        return;
    }
    if !config.aliases.iter().any(|existing| existing == trimmed) {
        config.aliases.push(trimmed.to_string());
        config.aliases.sort();
        config.aliases.dedup();
    }
}

fn tilde_display_path(path: &Path) -> String {
    dirs::home_dir()
        .and_then(|home| {
            path.strip_prefix(&home)
                .ok()
                .map(|relative| format!("~/{}", relative.display()))
        })
        .unwrap_or_else(|| path.display().to_string())
}

pub(super) fn onboarding_channel(
    root: &Path,
    agent: &mut crate::config::AgentDef,
    provider: &str,
    id: &str,
    name: &str,
) -> Result<crate::config::AgentChannelConfig, String> {
    let workspace = root.join("workspaces").join(&agent.id);
    let shown = tilde_display_path(&workspace);
    fs::create_dir_all(&workspace)
        .map_err(|error| format!("failed to create workspace {shown}: {error}"))?;
    agent.provider = provider.to_string();
    let mut channel = agent.channels.get(provider).cloned().unwrap_or_default();
    if let Some(existing) = channel.name.clone().filter(|existing| existing != name) {
        push_channel_alias(&mut channel, existing);
    }
    channel.id = Some(id.to_string());
    channel.name = Some(name.to_string());
    channel.provider = Some(provider.to_string());
    for moved in agent.channels.take_moved(provider, id) {
        channel.workspace = channel.workspace.or(moved.workspace);
        channel.prompt_file = channel.prompt_file.or(moved.prompt_file);
        channel.aliases.extend(moved.aliases);
    }
    channel.workspace = channel.workspace.or(Some(shown));
    Ok(channel)
}

pub(super) fn connect_agy_channel(config: &mut crate::config::Config, channel_id: &str) {
    config.agy_acp.enabled = true;
    let herdr = &mut config.session_hosts.herdr;
    if cfg!(unix)
        && let Some(endpoint) = &herdr.default_endpoint
    {
        herdr
            .channels
            .entry(channel_id.to_string())
            .or_insert_with(|| endpoint.clone());
    }
}

fn merge_org_channels(existing: &str, channels: &[InitChannel]) -> Result<String, String> {
    let schema = adk_runtime::services::org_catalog::parse_org_schema(existing)?;
    let mut value: serde_yaml::Value = serde_yaml::from_str(existing).map_err(|e| e.to_string())?;
    if !value.is_mapping()
        || !value["agents"].is_mapping()
        || [&value["channels"], &value["channels"]["by_id"]]
            .iter()
            .any(|value| !value.is_null() && !value.is_mapping())
    {
        return Err("org agents and channel bindings must be mappings".into());
    }
    let mut changed = false;
    for channel in channels {
        let (id, role) = (&channel.id, &channel.role);
        let existing_binding = schema.channels.as_ref().and_then(|channels| {
            channels
                .by_id
                .as_ref()
                .and_then(|bindings| bindings.get(id))
                .or_else(|| {
                    let by_name = channels.by_name.as_ref()?;
                    if by_name.enabled.unwrap_or(false) {
                        by_name.mappings.as_ref()?.get(&channel.name)
                    } else {
                        None
                    }
                })
        });
        if let Some(previous) = existing_binding
            .map(|binding| binding.agent.as_str())
            .or_else(|| value["channels"]["by_id"][id.as_str()]["agent"].as_str())
        {
            if previous != role {
                return Err(format!(
                    "channel {id} is already bound to role '{previous}', not '{role}'"
                ));
            }
        } else {
            value["channels"]["by_id"][id.as_str()]["agent"] =
                serde_yaml::Value::String(role.clone());
            changed = true;
        }
        if !schema.agents.contains_key(role) && value["agents"][role.as_str()].is_null() {
            value["agents"][role.as_str()]["display_name"] =
                serde_yaml::Value::String(role_display_name(role));
            changed = true;
        }
    }
    if changed {
        serde_yaml::to_string(&value).map_err(|e| e.to_string())
    } else {
        Ok(existing.to_string())
    }
}

fn role_display_name(role: &str) -> String {
    match role {
        "assistant" => "Assistant".to_string(),
        role => role.replace('-', " "),
    }
}

fn postgres_compose_yaml(database: &crate::config::DatabaseConfig) -> String {
    let password = database
        .password
        .clone()
        .unwrap_or_else(|| "agentdesk".to_string());
    format!(
        r#"services:
  postgres:
    image: postgres:17
    restart: unless-stopped
    ports:
      - "{port}:5432"
    environment:
      POSTGRES_DB: "{dbname}"
      POSTGRES_USER: "{user}"
      POSTGRES_PASSWORD: "{password}"
    volumes:
      - agentdesk-postgres:/var/lib/postgresql/data
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U {user} -d {dbname}"]
      interval: 5s
      timeout: 5s
      retries: 10

volumes:
  agentdesk-postgres:
"#,
        port = database.port,
        dbname = database.dbname,
        user = database.user,
        password = password,
    )
}

enum Artifact {
    Plain,
    Secret,
    Compose,
}

impl Artifact {
    fn write(self, path: &Path, content: &str, reconfigure: bool) -> io::Result<()> {
        if reconfigure && path.exists() {
            if fs::read_to_string(path).unwrap_or_default() == content {
                if !matches!(self, Self::Plain) {
                    audit_or_harden_secret_file(path, "init-secret-artifact");
                }
                return Ok(());
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("bak");
            let backup = path.with_extension(format!("{ext}.bak"));
            if !backup.exists() {
                let _ = fs::copy(path, &backup);
                if !matches!(self, Self::Plain) {
                    audit_or_harden_secret_file(&backup, "init-secret-artifact-backup");
                }
            }
        }
        match self {
            Self::Plain => fs::write(path, content),
            Self::Secret => write_secret_file(path, content),
            Self::Compose => write_secret_file_preserving_parent_mode(path, content),
        }
    }
}

pub fn write_with_backup(path: &Path, content: &str, reconfigure: bool) -> io::Result<()> {
    Artifact::Plain.write(path, content, reconfigure)
}

pub(super) fn onboarding_config_path(runtime_root: &Path) -> PathBuf {
    crate::config::config_path::config_path_in(runtime_root)
}

pub(super) fn load_onboarding_config(config_path: &Path) -> Result<crate::config::Config, String> {
    if config_path.is_file() {
        crate::config::load_from_path(config_path)
            .map_err(|e| format!("Failed to load config {}: {e}", config_path.display()))
    } else {
        Ok(crate::config::Config::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconfigure_org_keeps_existing_binding_and_adds_new_role_definition() {
        let existing = "version: 1\nagents:\n  assistant: {display_name: Assistant, model: sonnet}\nchannels:\n  by_id:\n    101: {agent: assistant, workspace: /tmp/existing}\n";
        let same = InitChannel {
            id: "101".into(),
            name: "existing".into(),
            role: "assistant".into(),
        };
        assert_eq!(
            merge_org_channels(existing, std::slice::from_ref(&same)).unwrap(),
            existing
        );
        let new = InitChannel {
            id: "102".into(),
            name: "new".into(),
            role: "developer".into(),
        };
        let yaml = merge_org_channels(existing, &[same, new]).unwrap();
        let parsed = adk_runtime::services::org_catalog::parse_org_schema(&yaml).unwrap();
        let bindings = parsed.channels.unwrap().by_id.unwrap();
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings["101"].agent, "assistant");
        assert_eq!(bindings["101"].workspace.as_deref(), Some("/tmp/existing"));
        assert_eq!(bindings["102"].agent, "developer");
        assert_eq!(parsed.agents["assistant"].model.as_deref(), Some("sonnet"));
        assert!(parsed.agents.contains_key("developer"));
        let conflict = InitChannel {
            id: "101".into(),
            name: "existing".into(),
            role: "developer".into(),
        };
        assert!(merge_org_channels(existing, &[conflict]).is_err());

        let by_name = "version: 1\nagents:\n  123: {display_name: Numeric}\nchannels:\n  by_name:\n    enabled: true\n    mappings: {existing: {agent: '123'}}\n";
        let named = InitChannel {
            id: "105".into(),
            name: "existing".into(),
            role: "123".into(),
        };
        assert_eq!(merge_org_channels(by_name, &[named]).unwrap(), by_name);
    }
}
