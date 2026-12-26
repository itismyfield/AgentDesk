#[path = "mcp_config/antigravity.rs"]
mod antigravity;
pub(crate) mod catalog;

pub use antigravity::sync as sync_antigravity_mcp_servers;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::{Config, MEMORY_SERVERS, McpServerAuthType, McpServerConfig};
use crate::services::discord::runtime_store::atomic_write;
use crate::services::provider::ProviderKind;
use crate::utils::home_path::env_first_home_dir as current_home_dir;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedMcpServer {
    name: String,
    url: String,
    bearer_token_env_var: Option<String>,
}

impl ResolvedMcpServer {
    fn bearer(&self) -> Result<Option<String>, String> {
        let unreadable = || format!("Cannot read the access key of MCP server {}", self.name);
        let key = |name: &String| crate::config::read_secret(name).ok_or_else(unreadable);
        self.bearer_token_env_var.as_ref().map(key).transpose()
    }
}

#[derive(Debug, Default, Deserialize)]
struct McpSyncState {
    #[serde(default)]
    managed_servers: BTreeSet<String>,
}

pub fn provider_has_memento_mcp(provider: &ProviderKind) -> bool {
    MEMORY_SERVERS
        .iter()
        .any(|name| provider_has_mcp_server(provider, name))
}

pub(crate) fn provider_has_mcp_server(provider: &ProviderKind, server_name: &str) -> bool {
    let normalized = server_name.trim();
    if normalized.is_empty() {
        return false;
    }

    match provider {
        ProviderKind::Claude => {
            runtime_config_contains_server(normalized)
                || claude_global_mcp_config_contains_server(normalized)
        }
        ProviderKind::Codex => {
            runtime_config_contains_server(normalized)
                || codex_config_path()
                    .is_some_and(|path| toml_mcp_config_contains_server(&path, normalized))
        }
        ProviderKind::Antigravity => current_home_dir().is_some_and(|home| {
            json_mcp_config_contains_server(
                &home.join(".gemini/config/mcp_config.json"),
                normalized,
            )
        }),
        _ => false,
    }
}

pub fn sync_codex_mcp_servers(config: &Config) -> Result<(), String> {
    let path = codex_config_path().ok_or("Codex home unavailable")?;
    sync_provider_file(config, "codex", &path, merge_codex_servers)
}

pub fn claude_config_path() -> Option<PathBuf> {
    Some(provider_home("CLAUDE_CONFIG_DIR", "")?.join(".claude.json"))
}

pub fn sync_claude_mcp_servers(config: &Config) -> Result<(), String> {
    let path = claude_config_path().ok_or("Claude home unavailable")?;
    sync_provider_file(config, "claude", &path, merge_claude_servers)
}

type ServerAccess = BTreeMap<String, (String, Option<String>)>;
type MergeServers =
    fn(&str, &BTreeSet<String>, &ServerAccess, &mut BTreeSet<String>) -> Result<String, String>;

fn sync_provider_file(
    config: &Config,
    provider: &str,
    path: &Path,
    merge: MergeServers,
) -> Result<(), String> {
    let root = crate::config::runtime_root().ok_or("AGENTDESK_ROOT_DIR is unavailable")?;
    let state_path =
        crate::runtime_layout::config_dir(&root).join(format!("{provider}-mcp-sync-state.json"));
    let resolved = resolved_mcp_servers(config);
    let managed = load_sync_state_from_path(&state_path).managed_servers;
    if resolved.is_empty() && managed.is_empty() {
        return Ok(());
    }
    let cli = crate::services::platform::resolve_provider_binary(provider);
    if cli.failure_kind.is_some() {
        return Err(format!("{provider} CLI not found"));
    }
    let mut conflicts = BTreeSet::new();
    let access: ServerAccess = resolved
        .into_values()
        .map(|server| {
            let key = server.bearer()?;
            Ok((server.name, (server.url, key)))
        })
        .collect::<Result<_, String>>()?;
    let failed = |error| format!("Failed to update {provider} MCP servers: {error}");
    std::fs::create_dir_all(path.parent().unwrap_or(path)).map_err(failed)?;
    crate::utils::secret_file::update_private_config(path, Duration::from_secs(2), |raw| {
        conflicts.clear();
        let next = merge(raw, &managed, &access, &mut conflicts).map_err(std::io::Error::other)?;
        Ok((next != raw).then_some(next))
    })
    .map_err(failed)?;
    let owned: Vec<_> = access
        .keys()
        .filter(|name| !conflicts.contains(*name))
        .collect();
    let state = json!({"managed_servers": owned});
    atomic_write(&state_path, &antigravity::render(&state)?)?;
    if !conflicts.is_empty() {
        return Err(format!(
            "{provider} MCP servers already owned by user: {conflicts:?}"
        ));
    }
    Ok(())
}

fn merge_claude_servers(
    raw: &str,
    managed: &BTreeSet<String>,
    access: &ServerAccess,
    conflicts: &mut BTreeSet<String>,
) -> Result<String, String> {
    let mut root: Value = serde_json::from_str(if raw.is_empty() { "{}" } else { raw })
        .map_err(|_| "Invalid Claude MCP configuration")?;
    let servers = antigravity::object_field(&mut root, "mcpServers")?;
    servers.retain(|name, _| !managed.contains(name) || access.contains_key(name));
    for (name, (url, key)) in access {
        if servers.contains_key(name) && !managed.contains(name) {
            conflicts.insert(name.clone());
            continue;
        }
        let mut entry = json!({"type":"http", "url":url});
        if let Some(key) = key {
            entry["headers"] = json!({"Authorization":format!("Bearer {key}")});
        }
        servers.insert(name.clone(), entry);
    }
    antigravity::render(&root)
}

fn merge_codex_servers(
    raw: &str,
    managed: &BTreeSet<String>,
    access: &ServerAccess,
    conflicts: &mut BTreeSet<String>,
) -> Result<String, String> {
    const INVALID: &str = "Invalid Codex MCP configuration";
    let mut document = raw.parse::<toml_edit::DocumentMut>().map_err(|_| INVALID)?;
    let servers = document
        .entry("mcp_servers")
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .ok_or(INVALID)?;
    for name in managed.iter().filter(|name| !access.contains_key(*name)) {
        servers.remove(name);
    }
    for (name, (url, key)) in access {
        if servers.contains_key(name) && !managed.contains(name) {
            conflicts.insert(name.clone());
            continue;
        }
        let mut entry = toml_edit::Table::new();
        entry.insert("url", toml_edit::value(url));
        if let Some(key) = key {
            let mut headers = toml_edit::InlineTable::new();
            headers.insert("Authorization", format!("Bearer {key}").into());
            entry.insert("http_headers", toml_edit::value(headers));
        }
        servers.insert(name, toml_edit::Item::Table(entry));
    }
    Ok(document.to_string())
}

fn resolved_mcp_servers(config: &Config) -> BTreeMap<String, ResolvedMcpServer> {
    config
        .mcp_servers
        .iter()
        .filter_map(|(name, server)| resolve_mcp_server(name, server))
        .map(|server| (server.name.clone(), server))
        .collect()
}

fn resolve_mcp_server(name: &str, server: &McpServerConfig) -> Option<ResolvedMcpServer> {
    let normalized_name = name.trim();
    let normalized_url = server.url.trim();
    if normalized_name.is_empty() || normalized_url.is_empty() {
        return None;
    }

    let bearer_token_env_var = server.auth.as_ref().and_then(|auth| match auth.auth_type {
        McpServerAuthType::Bearer => auth
            .token_env_var
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string),
    });

    Some(ResolvedMcpServer {
        name: normalized_name.to_string(),
        url: normalized_url.to_string(),
        bearer_token_env_var,
    })
}

fn load_runtime_mcp_servers() -> BTreeMap<String, ResolvedMcpServer> {
    load_runtime_config()
        .map(|config| resolved_mcp_servers(&config))
        .unwrap_or_default()
}

pub(crate) fn managed_memento_hook_identity(name: &str) -> Option<(String, String)> {
    let server = load_runtime_mcp_servers().remove(name)?;
    memento_hook_identity(server, crate::config::read_secret)
}

fn memento_hook_identity(
    server: ResolvedMcpServer,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Option<(String, String)> {
    let identity = match server.bearer_token_env_var {
        Some(name) => lookup(&name).filter(|value| !value.trim().is_empty())?,
        None => return None,
    };
    Some((server.url, identity))
}

#[test]
fn memento_writer_hook_identity_uses_managed_url_and_requires_configured_auth() {
    let server = ResolvedMcpServer {
        name: "memento".into(),
        url: "http://provider-specific.test/mcp".into(),
        bearer_token_env_var: Some("PROVIDER_TENANT_TOKEN".into()),
    };
    assert!(memento_hook_identity(server.clone(), |_| None).is_none());
    assert!(memento_hook_identity(server.clone(), |_| Some(String::new())).is_none());
    let mut oauth = server.clone();
    oauth.bearer_token_env_var = None;
    assert!(memento_hook_identity(oauth, |_| None).is_none());
    assert_eq!(
        memento_hook_identity(server, |name| {
            assert_eq!(name, "PROVIDER_TENANT_TOKEN");
            Some("provider-tenant".into())
        }),
        Some((
            "http://provider-specific.test/mcp".into(),
            "provider-tenant".into()
        ))
    );
}

fn runtime_config_contains_server(server_name: &str) -> bool {
    load_runtime_mcp_servers().contains_key(server_name)
}

fn load_runtime_config() -> Option<Config> {
    crate::config::runtime_config_optional()
}

fn load_sync_state_from_path(path: &Path) -> McpSyncState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<McpSyncState>(&raw).ok())
        .unwrap_or_default()
}

fn claude_user_mcp_config_path(home: &Path) -> PathBuf {
    let legacy = home.join(".claude/.mcp.json");
    if legacy.exists() {
        legacy
    } else {
        home.join(".claude.json")
    }
}

fn claude_global_mcp_config_contains_server(server_name: &str) -> bool {
    current_home_dir().is_some_and(|home| {
        json_mcp_config_contains_server(&claude_user_mcp_config_path(&home), server_name)
    })
}

fn provider_home(env: &str, default: &str) -> Option<PathBuf> {
    std::env::var_os(env)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(current_home_dir()?.join(default)))
}

fn codex_config_path() -> Option<PathBuf> {
    Some(provider_home("CODEX_HOME", ".codex")?.join("config.toml"))
}

fn toml_mcp_config_contains_server(path: &Path, server_name: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    raw.parse::<toml_edit::DocumentMut>().is_ok_and(|document| {
        document
            .get("mcp_servers")
            .and_then(toml_edit::Item::as_table_like)
            .is_some_and(|servers| servers.contains_key(server_name))
    })
}

fn json_mcp_config_contains_server(path: &Path, server_name: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    value
        .get("mcpServers")
        .and_then(Value::as_object)
        .is_some_and(|servers| servers.contains_key(server_name))
}

#[cfg(test)]
#[path = "mcp_config_retirement_tests.rs"]
mod retirement_tests;
