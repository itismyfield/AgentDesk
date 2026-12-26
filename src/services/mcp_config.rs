#[path = "mcp_config/antigravity.rs"]
mod antigravity;

pub use antigravity::sync as sync_antigravity_mcp_servers;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{Config, McpServerAuthType, McpServerConfig};
use crate::services::discord::runtime_store::atomic_write;
use crate::services::provider::ProviderKind;
use crate::utils::home_path::env_first_home_dir as current_home_dir;

const CODEX_SYNC_STATE_FILE: &str = "codex-mcp-sync-state.json";
const MEMENTO_SERVER_NAME: &str = "memento";
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedMcpServer {
    name: String,
    url: String,
    bearer_token_env_var: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CodexMcpSyncState {
    #[serde(default)]
    managed_servers: Vec<String>,
}

pub fn provider_has_memento_mcp(provider: &ProviderKind) -> bool {
    provider_has_mcp_server(provider, MEMENTO_SERVER_NAME)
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
            runtime_config_contains_server(normalized) || codex_config_contains_server(normalized)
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

struct CliSync {
    provider: &'static str,
    state_file: &'static str,
    remove: &'static [&'static str],
    add: fn(&ResolvedMcpServer) -> Vec<String>,
}

pub fn sync_codex_mcp_servers(config: &Config) -> Result<(), String> {
    sync_cli_mcp_servers(
        config,
        &CliSync {
            provider: "codex",
            state_file: CODEX_SYNC_STATE_FILE,
            remove: &["mcp", "remove"],
            add: |server| {
                let mut args = ["mcp", "add", &server.name, "--url", &server.url]
                    .map(String::from)
                    .to_vec();
                if let Some(token_env_var) = server
                    .bearer_token_env_var
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    args.extend(["--bearer-token-env-var".into(), token_env_var.into()]);
                }
                args
            },
        },
    )
}

pub fn sync_claude_mcp_servers(config: &Config) -> Result<(), String> {
    sync_cli_mcp_servers(
        config,
        &CliSync {
            provider: "claude",
            state_file: "claude-mcp-sync-state.json",
            remove: &["mcp", "remove", "--scope", "user"],
            add: |server| {
                let fixed = ["mcp", "add", "--transport", "http", "--scope", "user"];
                let mut args = fixed.map(String::from).to_vec();
                args.extend([server.name.clone(), server.url.clone()]);
                let key = server
                    .bearer_token_env_var
                    .as_deref()
                    .and_then(crate::credential::read_secret);
                args.extend(
                    key.into_iter().flat_map(|key| {
                        ["--header".into(), format!("Authorization: Bearer {key}")]
                    }),
                );
                args
            },
        },
    )
}

fn sync_cli_mcp_servers(config: &Config, cli: &CliSync) -> Result<(), String> {
    let runtime_root = crate::config::runtime_root()
        .ok_or_else(|| "AGENTDESK_ROOT_DIR is unavailable".to_string())?;
    let sync_state_path = crate::runtime_layout::config_dir(&runtime_root).join(cli.state_file);
    let desired = resolved_mcp_servers(config);
    let previous = load_codex_sync_state_from_path(&sync_state_path);
    let desired_names = desired.keys().cloned().collect::<BTreeSet<_>>();
    let previous_names = previous
        .managed_servers
        .into_iter()
        .collect::<BTreeSet<_>>();

    let resolution = crate::services::platform::resolve_provider_binary(cli.provider);
    let bin = match resolution.resolved_path {
        Some(path) => path,
        None => {
            if desired_names.is_empty() && previous_names.is_empty() {
                return Ok(());
            }
            return Err(format!("{} CLI not found", cli.provider));
        }
    };
    let remove = |name: &str| {
        let args: Vec<String> = cli
            .remove
            .iter()
            .copied()
            .chain([name])
            .map(String::from)
            .collect();
        run_codex_command_vec(&bin, &args)
    };

    for removed in previous_names.difference(&desired_names) {
        remove(removed)?;
    }

    for server in desired.values() {
        if previous_names.contains(&server.name) {
            let _ = remove(&server.name);
        }
        run_codex_command_vec(&bin, &(cli.add)(server))?;
    }

    let next_state = CodexMcpSyncState {
        managed_servers: desired_names.into_iter().collect(),
    };
    let serialized = serde_json::to_string_pretty(&next_state)
        .map_err(|error| format!("Failed to serialize MCP sync state: {error}"))?;
    atomic_write(&sync_state_path, &serialized)?;
    Ok(())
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

pub(crate) fn managed_memento_hook_identity() -> Option<(String, String)> {
    let server = load_runtime_mcp_servers().remove(MEMENTO_SERVER_NAME)?;
    memento_hook_identity(server, crate::credential::read_secret)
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

fn load_codex_sync_state_from_path(path: &Path) -> CodexMcpSyncState {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<CodexMcpSyncState>(&raw).ok())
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

fn codex_config_contains_server(server_name: &str) -> bool {
    let Some(path) = current_home_dir().map(|home| home.join(".codex").join("config.toml")) else {
        return false;
    };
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

fn run_codex_command_vec(codex_bin: &str, args: &[String]) -> Result<(), String> {
    let output = Command::new(codex_bin)
        .args(args)
        .output()
        .map_err(|error| format!("Failed to run `{codex_bin}`: {error}"))?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Err(crate::utils::redact::redact_known_secrets(
        &if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("`{codex_bin}` exited with code {:?}", output.status.code())
        },
    ))
}

#[cfg(test)]
#[path = "mcp_config_retirement_tests.rs"]
mod retirement_tests;
