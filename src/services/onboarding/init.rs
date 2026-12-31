use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::config::Config;
use crate::utils::secret_file::{
    audit_or_harden_secret_file, replace_secret_file, write_secret_file_preserving_parent_mode,
};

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

pub(super) fn default_shared_prompt() -> &'static str {
    r#"<!-- profile: all -->
## Communication
- Respond in the user's language.
- Discord 발신자는 `[User: NAME (ID: N)]` prefix로 구분한다.

## Work Style
- Plan briefly, verify before reporting done, fix bugs autonomously.
- Check `GET /api/docs` or `GET /api/docs/{group}/{category}` before guessing ADK API calls.
- ADK API 누락·오류 신고 방법은 `agentdesk guide api-friction` 참고. DB 직접 접근 금지.
<!-- /profile -->

<!-- profile: full -->
## Search Safety
- `grep -r` 직접 사용 대신 `rg` 또는 Grep tool (.gitignore 존중).
- 검색 범위는 필요한 하위 디렉터리로 한정.
- 부득이 시 `--exclude-dir={target,node_modules,.git,dist,build,.next}` 필수.
<!-- /profile -->

<!-- profile: review-lite -->
## Review 모드
- 한국어로 소통. 코드/문서 검증 후 평가. raw 로그 덤프 금지.
<!-- /profile -->
"#
}

pub(super) fn default_agent_prompt(role_id: &str) -> String {
    format!(
        r#"# {}

## identity
- role: {}
- mission: Assist with tasks in this channel

## working_rules
- Follow the shared agent rules
- Ask clarifying questions only when requirements are genuinely ambiguous
"#,
        role_id, role_id
    )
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

pub(super) fn merge_org_channels(
    existing: &str,
    channels: &[InitChannel],
    provider: &str,
) -> Result<String, String> {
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
            let binding = &mut value["channels"]["by_id"][id.as_str()];
            binding["agent"] = serde_yaml::Value::String(role.clone());
            binding["provider"] = serde_yaml::Value::String(provider.into());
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

pub(super) fn write_postgres_compose(
    root: &Path,
    database: &crate::config::DatabaseConfig,
) -> io::Result<()> {
    use rand::distributions::{Alphanumeric, DistString};

    if !database.enabled {
        return Ok(());
    }
    let path = root.join("docker-compose.postgres.yml");
    if path.is_file() {
        audit_or_harden_secret_file(&path, "init-secret-artifact");
        return Ok(());
    }
    let password = database
        .password
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| Alphanumeric.sample_string(&mut rand::rngs::OsRng, 32));
    let yaml = format!(
        r#"services:
  postgres:
    image: postgres:17
    restart: unless-stopped
    ports:
      - "127.0.0.1:{port}:5432"
    environment:
      POSTGRES_DB: {dbname}
      POSTGRES_USER: {user}
      POSTGRES_PASSWORD: {password}
    volumes:
      - agentdesk-postgres:/var/lib/postgresql/data
    healthcheck:
      test: ["CMD", "pg_isready", "-U", {user}, "-d", {dbname}]
      interval: 5s
      timeout: 5s
      retries: 10

volumes:
  agentdesk-postgres:
"#,
        port = database.port,
        dbname = serde_json::json!(database.dbname.replace('$', "$$")),
        user = serde_json::json!(database.user.replace('$', "$$")),
        password = serde_json::json!(password.replace('$', "$$")),
    );
    write_secret_file_preserving_parent_mode(&path, yaml)
}

pub(super) enum Artifact {
    Plain,
    Secret,
}

impl Artifact {
    pub(super) fn write(self, path: &Path, content: &str) -> io::Result<()> {
        if path.exists() {
            if fs::read_to_string(path).unwrap_or_default() == content {
                if !matches!(self, Self::Plain) {
                    audit_or_harden_secret_file(path, "init-secret-artifact");
                }
                return Ok(());
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("bak");
            let backup = path.with_extension(format!("{ext}.bak"));
            if !backup.exists() {
                fs::copy(path, &backup)?;
                if !matches!(self, Self::Plain) {
                    audit_or_harden_secret_file(&backup, "init-secret-artifact-backup");
                }
            }
        }
        match self {
            Self::Plain => fs::write(path, content),
            Self::Secret => replace_secret_file(path, content),
        }
    }
}

pub fn write_with_backup(path: &Path, content: &str) -> io::Result<()> {
    Artifact::Plain.write(path, content)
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
    fn onboarding_creates_local_postgres_once_per_installation() {
        let bot = super::super::fixture::PrimaryBot {
            guild_id: "123",
            token: "fixture",
            provider: "claude",
            owner_id: None,
            engine: None,
        };
        let mut generated = std::collections::HashSet::new();
        for input in [None, None, Some(""), Some("  "), Some("custom$input")] {
            let root = tempfile::tempdir().unwrap();
            let db = crate::config::DatabaseConfig {
                enabled: true,
                password: input.map(str::to_owned),
                ..Default::default()
            };
            let save = |again| bot.write_config(root.path(), &[], &Default::default(), &db, again);
            let config = save(false).unwrap();
            let compose = root.path().join("docker-compose.postgres.yml");
            let initial = fs::read(&compose).unwrap();
            let document: serde_json::Value = serde_yaml::from_slice(&initial).unwrap();
            let service = &document["services"]["postgres"];
            let binding = format!("127.0.0.1:{}:5432", db.port);
            assert!(service["ports"] == serde_json::json!([binding]));
            let env = &service["environment"];
            let password = env["POSTGRES_PASSWORD"].as_str().unwrap();
            if input.is_some_and(|s| !s.trim().is_empty()) {
                assert!(password == "custom$$input");
            } else {
                assert!(!password.trim().is_empty() && generated.insert(password.to_owned()));
            }
            save(true).unwrap();
            assert!(fs::read(compose).unwrap() == initial);
            assert!(crate::config::load_from_path(&config).unwrap().database == db);
        }
    }

    #[test]
    fn reconfigure_org_keeps_existing_binding_and_adds_new_role_definition() {
        let existing = "version: 1\nagents:\n  assistant: {display_name: Assistant, model: sonnet}\nchannels:\n  by_id:\n    101: {agent: assistant, workspace: /tmp/existing}\n";
        let same = InitChannel {
            id: "101".into(),
            name: "existing".into(),
            role: "assistant".into(),
        };
        assert_eq!(
            merge_org_channels(existing, std::slice::from_ref(&same), "codex").unwrap(),
            existing
        );
        let new = InitChannel {
            id: "102".into(),
            name: "new".into(),
            role: "developer".into(),
        };
        let yaml = merge_org_channels(existing, &[same, new], "codex").unwrap();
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
        assert!(merge_org_channels(existing, &[conflict], "codex").is_err());

        let by_name = "version: 1\nagents:\n  123: {display_name: Numeric}\nchannels:\n  by_name:\n    enabled: true\n    mappings: {existing: {agent: '123'}}\n";
        let named = InitChannel {
            id: "105".into(),
            name: "existing".into(),
            role: "123".into(),
        };
        assert_eq!(
            merge_org_channels(by_name, &[named], "codex").unwrap(),
            by_name
        );
    }
}
