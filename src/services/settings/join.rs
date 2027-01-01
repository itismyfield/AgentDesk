use crate::config::{self, AgentDef, ClusterRole, Config, WorkspaceConfig, session_hosts};
use crate::db::postgres::shared_config;
use crate::domain::provider::ProviderKind;
use crate::domain::provider_auth_profile::{DEFAULT_PROFILE_ID, FallbackPolicy};
use crate::domain::tool_text::redact_sensitive_for_placeholder;
use crate::services::cluster::node_registry;
use crate::services::cswap::{ClaudeAccount, CswapService};
use crate::services::provider_auth_profile::{
    ManagedHomeValidationMode, detect_relative_paths, extra_account_home,
    validate_managed_profile_home,
};
use crate::services::{org_catalog, runtime_store, session_host::registry};
use crate::utils::{format::expand_tilde_path, redact, secret_file};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{collections::BTreeMap, io, path::Path, time::Duration};

const KEY: &str = "runner_join_settings";

#[derive(Debug, Default, Deserialize)]
pub struct JoinSettings {
    profiles: Vec<(String, String)>,
    codex_primary: Option<String>,
    codex_fallback: Option<FallbackPolicy>,
    agents: Vec<AgentDef>,
    workspaces: BTreeMap<String, WorkspaceConfig>,
    resources: BTreeMap<String, u32>,
    gateway: Option<String>,
    engine: Option<String>,
}

fn check(value: &Value, at: &str) -> Result<(), String> {
    let private =
        |s: &str| redact::redact_known_secrets(s) != s || redact_sensitive_for_placeholder(s) != s;
    let secret = |s: &str| redact::is_secret_key_name(s) || redact::is_cookie_header_name(s);
    let arg = |s: &str| at.contains(".argv[") && secret(s.trim_start_matches('-'));
    let denied = || Err(format!("check private values in {at}"));
    match value {
        Value::Object(m) => m.iter().try_for_each(|(key, v)| {
            if private(key) || secret(key) {
                return denied();
            }
            check(v, &format!("{at}.{key}"))
        }),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| check(v, &format!("{at}[{i}]"))),
        Value::String(s) if private(s) || arg(s) => denied(),
        Value::String(s) => match serde_json::from_str(s) {
            Ok(v @ (Value::Object(_) | Value::Array(_))) => check(&v, at),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

pub(super) fn document(config: &Config, org: &Path) -> Result<String, String> {
    let mut profiles = Vec::new();
    let catalog = org_catalog::read_auth_catalog_at(org).map_err(|_| "invalid hub org.yaml")?;
    if let Some(auth) = &catalog
        && let Some(policy) = auth.fallback_policies.get("claude")
    {
        for id in &policy.project_profiles {
            let alias = &auth.profiles[id].cswap_account;
            profiles.push((id.clone(), alias.clone().ok_or("missing project alias")?));
        }
    }
    let mut workspaces = config.workspaces.clone();
    workspaces.retain(|_, w| !w.nodes.is_empty());
    let mut agents = Vec::new();
    for a in &config.agents {
        if !workspaces.values().any(|w| w.decision_agent == a.id) {
            continue;
        }
        let mut channels = json!({});
        for (key, c) in a.channels.iter() {
            channels[key] = json!({
                "id":c.id, "name":c.name, "aliases":c.aliases, "provider":c.provider,
                "workspace":c.workspace, "runtime":c.runtime, "model":c.model,
                "reasoning_effort":c.reasoning_effort, "tui_hosting":c.tui_hosting,
                "thread_inherit":c.thread_inherit, "e2e_cell":c.e2e_cell,
            });
        }
        agents.push(json!({
            "id": a.id, "name": a.name, "provider": a.provider, "channels": channels,
        }));
    }
    let data = json!({
        "profiles": profiles, "agents": agents,
        "codex_primary": catalog.as_ref().and_then(|auth| auth.primary_profiles.get("codex")),
        "codex_fallback": catalog.as_ref().and_then(|auth| auth.fallback_policies.get("codex")),
        "workspaces": workspaces, "resources": config.projects.resources,
        "gateway": config.cluster.preferred_node(),
        "engine": session_hosts::onboarding_default(config),
    });
    check(&data, "settings")?;
    Ok(data.to_string())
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

pub async fn read(pool: &PgPool, node: &str) -> Result<JoinSettings, &'static str> {
    let text = shared_config::value(pool, KEY)
        .await
        .map_err(|_| "could not read runner settings")?
        .ok_or("허브 설정 게시 경고를 확인하고 해당 항목을 고친 뒤 허브 설정을 다시 불러오세요.")?;
    let mut data: JoinSettings = serde_json::from_str(&text)
        .map_err(|_| "invalid hub settings, check hub and runner versions")?;
    data.workspaces
        .retain(|_, w| w.nodes.iter().any(|n| n == node));
    data.agents
        .retain(|a| data.workspaces.values().any(|w| w.decision_agent == a.id));
    Ok(data)
}

fn codex_login_home(id: &str) -> Option<std::path::PathBuf> {
    let provider = ProviderKind::Codex;
    let path = extra_account_home(&provider, id).ok()?;
    validate_managed_profile_home(&provider, id, &path, ManagedHomeValidationMode::Existing)
        .ok()?;
    detect_relative_paths(&provider)
        .iter()
        .any(|name| path.join(name).is_file())
        .then_some(path)
}

fn fallback_ids(policy: &FallbackPolicy) -> impl Iterator<Item = &String> {
    policy.fallback_profile.iter().chain(&policy.priority)
}

impl JoinSettings {
    pub fn fill(&self, config: &mut Config, path: &Path) -> Result<(), String> {
        let spaces = &mut config.workspaces;
        for (id, w) in &self.workspaces {
            let local = spaces.entry(id.clone()).or_insert_with(|| w.clone());
            if local != w {
                tracing::warn!(workspace = %id, "workspace differs from hub, keeping local settings");
            }
        }
        for (name, n) in &self.resources {
            config.projects.resources.entry(name.clone()).or_insert(*n);
        }
        for agent in &self.agents {
            if !config.agents.iter().any(|local| local.id == agent.id) {
                config.agents.push(agent.clone());
            }
        }
        if config.cluster.preferred_node().is_none() {
            config
                .cluster
                .gateway_preferred_instance_id
                .clone_from(&self.gateway);
        }
        self.fill_engine(config);
        config::validate_config(config).map_err(|_| "invalid runner execution settings")?;
        if !self.profiles.is_empty() || self.has_codex_accounts() {
            let org = path.with_file_name("org.yaml");
            let edit = |raw: &str| self.fill_org(raw);
            secret_file::update_private_config(&org, Duration::from_secs(1), edit)
                .map_err(|_| "cannot add project accounts to org.yaml")?;
        }
        Ok(())
    }

    fn fill_engine(&self, config: &mut Config) {
        if cfg!(windows) || self.workspaces.is_empty() || config.session_hosts != Default::default()
        {
            return;
        }
        let choice = self.engine.as_deref();
        if let Err(error) =
            session_hosts::configure_onboarding_core(config, choice, registry::onboarding_core)
        {
            tracing::warn!(%error, "could not set the hub's terminal engine on this runner");
        }
    }

    fn fill_org(&self, raw: &str) -> io::Result<Option<String>> {
        let mut org: Value = if raw.trim().is_empty() {
            json!({"version":1,"agents":{}})
        } else {
            org_catalog::RegistrationDocument::decode(raw).map_err(io::Error::other)?;
            serde_yaml::from_str(raw).map_err(io::Error::other)?
        };
        let original = org.clone();
        for (id, alias) in &self.profiles {
            if org["provider_auth_profiles"].get(id).is_none() {
                org["provider_auth_profiles"][id] =
                    json!({"provider":"claude","cswap_account":alias});
            }
        }
        if !self.profiles.is_empty()
            && org["provider_auth_fallbacks"]["claude"]
                .get("project_profiles")
                .is_none()
        {
            let policy = &mut org["provider_auth_fallbacks"]["claude"];
            policy["project_profiles"] = self.profiles.iter().map(|(id, _)| json!(id)).collect();
        }
        if self.has_codex_accounts() {
            self.fill_codex(&mut org);
        }
        if original == org {
            return Ok(None);
        }
        let rendered = serde_yaml::to_string(&org).map_err(io::Error::other)?;
        org_catalog::parse_org_schema(&rendered).map_err(io::Error::other)?;
        Ok(Some(rendered))
    }

    fn has_codex_accounts(&self) -> bool {
        !self.workspaces.is_empty()
            && (self.codex_primary.is_some() || self.codex_fallback.is_some())
    }

    fn fill_codex(&self, org: &mut Value) {
        let primary = self
            .codex_primary
            .as_ref()
            .filter(|_| org["provider_auth_primary_profiles"].get("codex").is_none());
        let fallback = self
            .codex_fallback
            .as_ref()
            .filter(|_| org["provider_auth_fallbacks"].get("codex").is_none());
        let mut add = |id: &String| {
            if id == DEFAULT_PROFILE_ID {
                return true;
            }
            let Some(home) = codex_login_home(id) else {
                return false;
            };
            if org["provider_auth_profiles"].get(id).is_none() {
                org["provider_auth_profiles"][id] = json!({"provider":"codex","home":home});
            }
            true
        };
        let primary = primary.filter(|id| add(id));
        let mut complete = true;
        for id in fallback.into_iter().flat_map(fallback_ids) {
            complete &= add(id);
        }
        if let Some(id) = primary {
            org["provider_auth_primary_profiles"]["codex"] = json!(id);
        }
        if let Some(policy) = fallback.filter(|_| complete) {
            org["provider_auth_fallbacks"]["codex"] = json!(policy);
        }
    }

    pub(super) fn missing_dirs(&self) -> impl Iterator<Item = String> {
        self.agents
            .iter()
            .flat_map(|a| a.channels.iter())
            .filter_map(|(_, c)| c.workspace())
            .filter(|d| !expand_tilde_path(d).is_dir())
    }

    pub(super) fn unassigned_message(&self, node: &str) -> Option<String> {
        self.workspaces.is_empty().then(|| {
            format!(
                "허브가 이 컴퓨터({node})에 배정한 작업 공간이 없습니다. 프로젝트 일을 맡기려면 \
                 허브의 agentdesk.yaml에서 workspaces.<작업 공간 ID>.nodes에 {node}를 넣은 뒤 \
                 이 컴퓨터의 AgentDesk를 다시 시작하세요."
            )
        })
    }

    fn report_missing_codex(&self) {
        if !self.has_codex_accounts() {
            return;
        }
        let extra = self.codex_fallback.iter().flat_map(fallback_ids);
        let ids = self
            .codex_primary
            .iter()
            .chain(extra)
            .collect::<std::collections::BTreeSet<_>>();
        for id in ids {
            if id != DEFAULT_PROFILE_ID && codex_login_home(id).is_none() {
                eprintln!(
                    "이 컴퓨터에서 Codex 계정 {id}에 로그인한 뒤 AgentDesk를 다시 시작하세요."
                );
            }
        }
    }

    pub async fn report_missing(&self, node: &str) {
        self.report_missing_codex();
        if let Some(message) = self.unassigned_message(node) {
            eprintln!("{message}");
        }
        for dir in self.missing_dirs() {
            eprintln!("이 컴퓨터에 작업 폴더가 없습니다. {dir}");
        }
        if self.profiles.is_empty() {
            return;
        }
        let service = CswapService::global();
        let message = match service.list_accounts(String::new(), None).await {
            Ok(list) => self.missing_message(&list.accounts),
            Err(_) => Some("cswap 로그인 이름을 확인하지 못했습니다.".into()),
        };
        if let Some(message) = message {
            eprintln!("{message}");
        }
    }

    pub(super) fn missing_message(&self, accounts: &[ClaudeAccount]) -> Option<String> {
        let mut known = accounts
            .iter()
            .filter_map(|a| a.extra.get("alias")?.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let mut missing = Vec::new();
        for (_, name) in &self.profiles {
            if !name.contains('@') && known.insert(name.as_str()) {
                missing.push(name.as_str());
            }
        }
        let names = missing.join(", ");
        (!names.is_empty())
            .then(|| format!("이 컴퓨터에 다음 이름의 cswap 로그인이 필요합니다: {names}"))
    }
}

pub async fn prepare_server(pool: &PgPool, config: &mut Config) -> Result<(), String> {
    super::startup::startup_reseed_with_warmup_pool(pool, config).await?;
    if config.cluster.enabled
        && config.cluster.role == ClusterRole::Runner
        && let Some(path) = config.runtime_source.as_ref().map(|s| s.path.clone())
        && let Err(error) = supplement(pool, config, &path).await
    {
        tracing::warn!(%error, "could not supplement runner settings, using local configuration");
    }
    Ok(())
}

async fn supplement(pool: &PgPool, config: &mut Config, path: &Path) -> Result<(), String> {
    let node = node_registry::resolve_instance_id(&config.cluster);
    let mut draft = config.clone();
    let settings = read(pool, &node).await?;
    if let Some(message) = settings.unassigned_message(&node) {
        tracing::warn!("{message}");
    }
    let at = path.to_path_buf();
    let filled = tokio::task::spawn_blocking(move || {
        settings.fill(&mut draft, &at)?;
        settings.report_missing_codex();
        Ok::<_, String>(draft)
    });
    let draft = filled.await.map_err(|_| "runner settings task stopped")??;
    if draft != *config {
        config::save_to_path(path, &draft).map_err(|_| "cannot save runner settings")?;
        *config = draft;
    }
    Ok(())
}
