use super::*;

const EXCLUDED_MEMENTO_TOOLS: &[&str] = &[
    "apply_update",
    "check_update",
    "memory_consolidate",
    "session_rotate",
    "reflect",
];
const MEMENTO_HOOK: &str = "agentdesk-memento";
const MEMENTO_HOOK_ARGS: &str =
    " claude-hook-relay --endpoint '' --provider antigravity --event PreToolUse --session-id ''";
const STATE_FILE: &str = "antigravity-mcp-sync-state.json";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct SyncState {
    managed_servers: BTreeSet<String>,
    managed_allow: BTreeMap<String, BTreeSet<String>>,
}

pub fn sync(config: &Config) -> Result<(), String> {
    let home = current_home_dir().ok_or("Antigravity home unavailable")?;
    let root = crate::config::runtime_root().ok_or("AGENTDESK_ROOT_DIR is unavailable")?;
    let state_path = crate::runtime_layout::config_dir(&root).join(STATE_FILE);
    std::fs::create_dir_all(state_path.parent().unwrap())
        .map_err(|_| "Cannot create MCP sync directory")?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state_path.with_extension("lock"))
        .map_err(|_| "Cannot open Antigravity MCP sync lock")?;
    lock.try_lock()
        .map_err(|_| "Antigravity MCP sync already running")?;
    let mut state: SyncState = serde_json::from_value(read_object(&state_path)?)
        .map_err(|_| "Invalid Antigravity MCP sync state")?;
    let desired = desired_servers(config, &home)?;
    if desired.is_empty() && state.managed_servers.is_empty() && state.managed_allow.is_empty() {
        return Ok(());
    }
    let config_path = home.join(".gemini/config/mcp_config.json");
    let settings_path = home.join(".gemini/antigravity-cli/settings.json");
    let mut target = read_object(&config_path)?;
    let mut settings = read_object(&settings_path)?;
    let previous_settings = settings.clone();
    let servers = object_field(&mut target, "mcpServers")?;
    for removed in state
        .managed_servers
        .iter()
        .filter(|name| !desired.contains_key(*name))
    {
        servers.remove(removed);
    }
    for (name, entry) in &desired {
        servers.insert(name.clone(), entry.clone());
    }
    let permissions = object_field(&mut settings, "permissions")?;
    let allow = permissions
        .entry("allow")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("Antigravity permissions.allow must be an array")?;
    let catalogs = discover_catalogs(&desired)?;
    let mut pending_state = state.clone();
    let mut failed = false;
    let names: BTreeSet<_> = desired
        .keys()
        .chain(state.managed_allow.keys())
        .cloned()
        .collect();
    for name in names {
        let rules = if !desired.contains_key(&name) {
            BTreeSet::new()
        } else if let Some(Ok(tools)) = catalogs.get(&name) {
            tools
                .iter()
                .filter(|tool| {
                    !MEMORY_SERVERS.contains(&name.as_str())
                        || !EXCLUDED_MEMENTO_TOOLS.contains(&tool.as_str())
                })
                .map(|tool| format!("mcp({name}/{tool})"))
                .collect()
        } else {
            failed = true;
            continue;
        };
        let previous = state.managed_allow.remove(&name).unwrap_or_default();
        allow.retain(|rule| {
            !rule
                .as_str()
                .is_some_and(|rule| previous.contains(rule) && !rules.contains(rule))
        });
        let mut owned: BTreeSet<_> = previous.intersection(&rules).cloned().collect();
        for rule in rules {
            if !allow.iter().any(|value| value.as_str() == Some(&rule)) {
                allow.push(Value::String(rule.clone()));
                owned.insert(rule);
            }
        }
        if !owned.is_empty() {
            state.managed_allow.insert(name, owned);
        }
    }
    state.managed_servers = desired.keys().cloned().collect();
    pending_state
        .managed_servers
        .extend(state.managed_servers.iter().cloned());
    for (name, rules) in &state.managed_allow {
        pending_state
            .managed_allow
            .entry(name.clone())
            .or_default()
            .extend(rules.iter().cloned());
    }
    publish(
        &state_path,
        &serde_json::to_value(pending_state).map_err(|_| "Cannot serialize MCP sync state")?,
    )?;
    publish_servers(&config_path, &target)?;
    if settings != previous_settings {
        publish(&settings_path, &settings)?;
    }
    sync_memento_hook(config, &home)?;
    publish(
        &state_path,
        &serde_json::to_value(state).map_err(|_| "Cannot serialize MCP sync state")?,
    )?;
    if failed {
        Err("Antigravity tool discovery failed; existing allow rules preserved".into())
    } else {
        Ok(())
    }
}

fn sync_memento_hook(config: &Config, home: &Path) -> Result<(), String> {
    let path = home.join(".gemini/config/hooks.json");
    let previous = read_object(&path)?;
    let mut hooks = previous.clone();
    let hook = object_field(&mut hooks, MEMENTO_HOOK)?;
    let mut groups = match hook.remove("PreToolUse") {
        Some(Value::Array(groups)) => groups,
        None => Vec::new(),
        Some(_) => return Err("Antigravity PreToolUse hooks must be an array".into()),
    };
    groups.retain_mut(|group| {
        let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            return true;
        };
        let before = handlers.len();
        handlers.retain(|handler| {
            !handler["command"]
                .as_str()
                .is_some_and(|command| command.ends_with(MEMENTO_HOOK_ARGS))
        });
        handlers.len() == before || !handlers.is_empty()
    });
    let guarded = resolved_mcp_servers(config).values().any(|server| {
        MEMORY_SERVERS.contains(&server.name.as_str()) && server.bearer_token_env_var.is_some()
    });
    if cfg!(unix) && guarded {
        let exe = std::env::current_exe().map_err(|_| "AgentDesk executable is unavailable")?;
        let command = format!(
            "'{}'{MEMENTO_HOOK_ARGS}",
            exe.to_string_lossy().replace('\'', r"'\''")
        );
        groups.push(json!({
            "matcher": "call_mcp_tool",
            "hooks": [{"type": "command", "command": command, "timeout": 5}]
        }));
    }
    if !groups.is_empty() {
        hook.insert("PreToolUse".into(), Value::Array(groups));
    }
    if hook.is_empty() {
        hooks.as_object_mut().unwrap().remove(MEMENTO_HOOK);
    }
    if hooks != previous {
        publish(&path, &hooks)?;
    }
    Ok(())
}

fn read_object(path: &Path) -> Result<Value, String> {
    let value = match std::fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => json!({}),
        Ok(raw) => {
            serde_json::from_str::<Value>(&raw).map_err(|_| "Invalid MCP synchronization JSON")?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(_) => return Err("Cannot read MCP synchronization JSON".into()),
    };
    if !value.is_object() {
        return Err("MCP synchronization JSON must be an object".into());
    }
    Ok(value)
}

pub(super) fn object_field<'a>(
    root: &'a mut Value,
    key: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    root.as_object_mut()
        .ok_or("MCP configuration must be an object")?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("MCP configuration field {key} must be an object"))
}

pub(super) fn render(value: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|_| "Cannot serialize MCP configuration".into())
}

fn publish(path: &Path, value: &Value) -> Result<(), String> {
    atomic_write(path, &render(value)?)
}

#[cfg(unix)]
fn publish_servers(path: &Path, value: &Value) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    crate::domain::atomic_write::prepare_with_permissions(
        path,
        &render(value)?,
        std::fs::Permissions::from_mode(0o600),
    )
    .and_then(|prepared| prepared.publish())
    .map(|_| ())
    .map_err(crate::services::disk_monitor::atomic_write_error)
}

#[cfg(not(unix))]
use self::publish as publish_servers;

fn desired_servers(config: &Config, home: &Path) -> Result<BTreeMap<String, Value>, String> {
    let mut desired = BTreeMap::new();
    for (name, server) in resolved_mcp_servers(config) {
        let mut entry = json!({"disabled":false,"serverUrl":server.url});
        if let Some(token) = server
            .bearer_token_env_var
            .and_then(|name| crate::config::read_secret(&name))
        {
            entry["headers"] = json!({"Authorization":format!("Bearer {}", token.trim())});
        }
        desired.insert(name, entry);
    }
    let source = read_object(&claude_user_mcp_config_path(home))?;
    if let Some(servers) = source.get("mcpServers") {
        let servers = servers
            .as_object()
            .ok_or("Claude mcpServers must be an object")?;
        for (name, server) in servers {
            let Some(url) = server.get("url").and_then(Value::as_str) else {
                continue;
            };
            let mut entry = json!({"disabled":false,"serverUrl":url});
            if server.get("headersHelper").is_some()
                && server["headers"].as_object().is_none_or(Map::is_empty)
            {
                continue;
            }
            if let Some(headers) = server.get("headers") {
                entry["headers"] = headers.clone();
            }
            desired.entry(name.clone()).or_insert(entry);
        }
    }
    if desired.iter().any(|(name, entry)| {
        !catalog::valid_atom(name)
            || !reqwest::Url::parse(entry["serverUrl"].as_str().unwrap_or_default())
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
    }) {
        return Err("Invalid Antigravity MCP server name or HTTP URL".into());
    }
    Ok(desired)
}

type Catalogs = BTreeMap<String, Result<BTreeSet<String>, String>>;

fn discover_catalogs(servers: &BTreeMap<String, Value>) -> Result<Catalogs, String> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| "Cannot initialize MCP discovery runtime")?;
                runtime.block_on(async {
                    use futures::StreamExt;
                    let client = catalog::client()?;
                    Ok(futures::stream::iter(servers.iter().map(|(name, entry)| {
                        let client = &client;
                        async move {
                            let tools = catalog::tools(client, entry).await;
                            (name.clone(), tools)
                        }
                    }))
                    .buffer_unordered(4)
                    .collect()
                    .await)
                })
            })
            .join()
            .map_err(|_| "MCP discovery worker failed")?
    })
}

#[cfg(test)]
#[path = "antigravity_tests.rs"]
mod tests;
