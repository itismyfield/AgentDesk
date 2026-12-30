use crate::config::{
    self, AgentChannelConfig, AgentChannels, AgentDef, ClusterRole, Config, WorkspaceConfig,
};
use crate::db::postgres::shared_config;
use crate::services::cswap::{ClaudeAccount, CswapService};
use crate::services::{org_catalog, runtime_store};
use crate::utils::{redact, secret_file};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use std::{collections::BTreeMap, io, path::Path, time::Duration};

const KEY: &str = "runner_join_settings";

#[derive(Debug, Default, Deserialize)]
pub struct JoinSettings {
    profiles: Vec<(String, String)>,
    agents: Vec<AgentDef>,
    workspaces: BTreeMap<String, WorkspaceConfig>,
    resources: BTreeMap<String, u32>,
}

pub(super) fn document(config: &Config, org: &Path) -> Result<String, String> {
    let mut profiles = Vec::new();
    if let Some(auth) =
        org_catalog::read_auth_catalog_at(org).map_err(|_| "invalid hub org.yaml")?
        && let Some(policy) = auth.fallback_policies.get("claude")
    {
        for id in &policy.project_profiles {
            let alias = auth.profiles[id]
                .cswap_account
                .as_deref()
                .ok_or("missing project alias")?;
            profiles.push((id.clone(), alias.to_owned()));
        }
    }
    let mut agents = Vec::new();
    for agent in &config.agents {
        let mut channels = AgentChannels::default();
        for (key, channel) in agent.channels.iter() {
            channels.insert(
                key,
                AgentChannelConfig {
                    id: channel.id.clone(),
                    name: channel.name.clone(),
                    provider: channel.provider.clone(),
                    workspace: channel.workspace.clone(),
                    runtime: channel.runtime.clone(),
                    model: channel.model.clone(),
                    reasoning_effort: channel.reasoning_effort.clone(),
                    tui_hosting: channel.tui_hosting,
                    thread_inherit: channel.thread_inherit,
                    e2e_cell: channel.e2e_cell,
                    ..Default::default()
                },
            );
        }
        agents.push(json!({
            "id": agent.id, "name": agent.name, "provider": agent.provider, "channels": channels,
        }));
    }
    let data = json!({
        "profiles": profiles, "agents": agents,
        "workspaces": config.workspaces, "resources": config.projects.resources,
    });
    let text = data.to_string();
    if text.contains('@')
        || text != redact::serialize_redacted_json(&data, "***", redact::redact_known_secrets)
        || config
            .workspaces
            .values()
            .flat_map(|w| w.tools.values())
            .any(|t| t.argv.iter().any(|a| redact::is_secret_key_name(a)))
    {
        return Err("remove private values from project execution settings".into());
    }
    Ok(text)
}

pub async fn publish(pool: &PgPool, config: &Config) -> Result<(), String> {
    if config.cluster.enabled && config.cluster.role == ClusterRole::Hub {
        let path = runtime_store::org_schema_path().ok_or("missing hub config directory")?;
        let data = document(config, &path)?;
        shared_config::put_permanent_kv_meta(pool, KEY, &data)
            .await
            .map_err(|_| "could not publish runner settings")?;
    }
    Ok(())
}

pub async fn read(pool: &PgPool) -> Result<Option<JoinSettings>, &'static str> {
    shared_config::value(pool, KEY)
        .await
        .map_err(|_| "could not read runner settings")?
        .map(|text| serde_json::from_str(&text).map_err(|_| "invalid hub runner settings"))
        .transpose()
}

fn fill_map<T: Clone>(local: &mut BTreeMap<String, T>, shared: &BTreeMap<String, T>) -> bool {
    let before = local.len();
    for (name, value) in shared {
        local.entry(name.clone()).or_insert_with(|| value.clone());
    }
    local.len() != before
}

impl JoinSettings {
    pub fn fill(&self, config: &mut Config, path: &Path) -> Result<bool, String> {
        let mut changed = fill_map(&mut config.workspaces, &self.workspaces);
        changed |= fill_map(&mut config.projects.resources, &self.resources);
        for agent in &self.agents {
            if !config.agents.iter().any(|local| local.id == agent.id) {
                config.agents.push(agent.clone());
                changed = true;
            }
        }
        config::validate_config(config).map_err(|_| "invalid runner execution settings")?;
        if !self.profiles.is_empty() {
            let org = path.with_file_name("org.yaml");
            std::fs::create_dir_all(org.parent().unwrap())
                .map_err(|_| "cannot create config directory")?;
            secret_file::update_private_config(&org, Duration::from_secs(1), |raw| {
                self.fill_org(raw)
            })
            .map_err(|_| "cannot add project accounts to org.yaml")?;
        }
        Ok(changed)
    }

    fn fill_org(&self, raw: &str) -> io::Result<Option<String>> {
        use serde_yaml::Value;
        let source = if raw.trim().is_empty() {
            "version: 1\nagents: {}"
        } else {
            org_catalog::RegistrationDocument::decode(raw).map_err(io::Error::other)?;
            raw
        };
        let mut org: Value = serde_yaml::from_str(source).map_err(io::Error::other)?;
        let original = org.clone();
        for (id, alias) in &self.profiles {
            if org["provider_auth_profiles"].get(id.as_str()).is_none() {
                org["provider_auth_profiles"][id.as_str()] =
                    serde_yaml::to_value(json!({"provider":"claude", "cswap_account":alias}))
                        .map_err(io::Error::other)?;
            }
        }
        if org["provider_auth_fallbacks"]["claude"]
            .get("project_profiles")
            .is_none()
        {
            let ids: Vec<_> = self.profiles.iter().map(|(id, _)| id).collect();
            org["provider_auth_fallbacks"]["claude"]["project_profiles"] =
                serde_yaml::to_value(ids).map_err(io::Error::other)?;
        }
        if original == org {
            return Ok(None);
        }
        let rendered = serde_yaml::to_string(&org).map_err(io::Error::other)?;
        org_catalog::parse_org_schema(&rendered).map_err(io::Error::other)?;
        Ok(Some(rendered))
    }

    pub async fn report_missing(&self) {
        if self.profiles.is_empty() {
            return;
        }
        let Ok(list) = CswapService::global()
            .list_accounts(String::new(), None)
            .await
        else {
            eprintln!("cswap 로그인 이름을 확인하지 못했습니다.");
            return;
        };
        if let Some(message) = self.missing_message(&list.accounts) {
            eprintln!("{message}");
        }
    }

    pub(super) fn missing_message(&self, accounts: &[ClaudeAccount]) -> Option<String> {
        let mut aliases = accounts
            .iter()
            .filter_map(|row| row.extra.get("alias")?.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let missing = self
            .profiles
            .iter()
            .map(|(_, name)| name.as_str())
            .filter(|&name| !name.contains('@') && aliases.insert(name))
            .collect::<Vec<_>>();
        (!missing.is_empty()).then(|| {
            format!(
                "이 컴퓨터에 다음 이름의 cswap 로그인이 필요합니다: {}",
                missing.join(", ")
            )
        })
    }
}

pub async fn prepare_server(pool: &PgPool, config: &mut Config) -> Result<(), String> {
    super::startup::startup_reseed_with_warmup_pool(pool, config).await?;
    if config.cluster.enabled
        && config.cluster.role == ClusterRole::Runner
        && let Some(path) = config.runtime_source.as_ref().map(|s| s.path.clone())
        && let Some(settings) = read(pool).await?
        && settings.fill(config, &path)?
    {
        config::save_to_path(&path, config).map_err(|_| "cannot save runner settings")?;
    }
    Ok(())
}
