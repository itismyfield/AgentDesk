use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::config::{BotConfig, Config, DatabaseConfig};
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

pub struct PrimaryBot<'a> {
    pub guild_id: &'a str,
    pub token: &'a str,
    pub provider: &'a str,
    pub owner_id: Option<&'a str>,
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
        channels: &[(String, String)],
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
        let yaml = if reconfigure && org.exists() {
            let mut existing = fs::read_to_string(&org).unwrap_or_default();
            for (id, role) in channels {
                if !existing.contains(&format!("\"{id}\":"))
                    && let Some(pos) = existing.find("  by_id:")
                {
                    let insert_at = existing[pos..]
                        .find('\n')
                        .map_or(existing.len(), |n| pos + n + 1);
                    existing.insert_str(insert_at, &channel_entry(id, role));
                }
            }
            existing
        } else {
            org_yaml(org_name, channels)
        };
        write_with_backup(&org, &yaml, reconfigure)
            .map_err(|e| format!("Failed to write {}: {e}", org.display()))?;

        let config = self.write_config(
            root,
            channels
                .iter()
                .filter_map(|(id, _)| id.parse::<u64>().ok())
                .collect(),
            database,
            reconfigure,
        )?;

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
        allowed: Vec<u64>,
        database: &DatabaseConfig,
        reconfigure: bool,
    ) -> Result<PathBuf, String> {
        let path = onboarding_config_path(root);
        let mut config = load_onboarding_config(&path)?;
        self.apply(&mut config)?.auth.allowed_channel_ids =
            (!allowed.is_empty()).then_some(allowed);
        config.database = database.clone();
        let rendered = crate::config::render_config_for_path(&path, &config)
            .map_err(|e| format!("Failed to render config {}: {e:#}", path.display()))?;
        Artifact::Secret
            .write(&path, &rendered, reconfigure)
            .map_err(|e| format!("Failed to write config {}: {e}", path.display()))?;

        Ok(path)
    }
}

fn org_yaml(name: &str, channels: &[(String, String)]) -> String {
    let roles: std::collections::BTreeSet<_> = channels.iter().map(|(_, role)| role).collect();
    let mut yaml = format!(
        r#"version: 1
name: "{name}"

prompts_root: "config"
skills_root: "skills"

agents:
"#,
    );
    for role in roles {
        let display_name = match role.as_str() {
            "assistant" => "Assistant".to_string(),
            role => role.replace('-', " "),
        };
        yaml.push_str(&format!(
            "  {role}:\n    display_name: \"{display_name}\"\n"
        ));
    }
    yaml.push_str("\nchannels:\n  by_id:\n");
    for (channel_id, role) in channels {
        yaml.push_str(&channel_entry(channel_id, role));
    }
    yaml
}

fn channel_entry(channel_id: &str, role: &str) -> String {
    format!("    \"{channel_id}\":\n      agent: {role}\n")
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
