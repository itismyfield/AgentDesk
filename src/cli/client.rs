//! CLI client subcommands that call the AgentDesk HTTP API.

use crate::config;
use serde_json::Value;

mod transport;
pub(crate) use transport::get_json_at;
use transport::request_json;
pub(crate) use transport::{LOCAL_POST_READ, get_local_with, post_local_with};
#[cfg(test)]
pub(crate) use transport::{LocalPostError, post_local};
pub(crate) use transport::{post_full, post_json_local_at};
mod runtime_config;
pub(crate) use runtime_config::payload as runtime_config_payload;

/// Resolve the API base URL from config or environment.
pub fn api_base() -> String {
    if let Ok(url) = std::env::var("AGENTDESK_API_URL") {
        return url.trim_end_matches('/').to_string();
    }
    let cfg = config::runtime_config();
    cfg.server.local_base_url()
}

/// Build a ureq agent (shared across calls).
fn agent() -> ureq::Agent {
    ureq::Agent::new()
}

/// Get the auth token from config.
fn auth_token() -> Option<String> {
    let cfg = config::runtime_config();
    cfg.server.auth_token.clone()
}

fn print_json(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).unwrap());
}

fn parse_error_message(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|msg| !msg.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            let trimmed = body.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
}

/// Assemble the error message for an HTTP *status* failure — the server
/// answered with a non-2xx code. Deliberately hint-free: the server is
/// reachable, so a "dcserver not running" hint would only mislead.
fn status_error_message(code: u16, body: &str) -> String {
    parse_error_message(body)
        .map(|msg| format!("Request failed ({code}): {msg}"))
        .unwrap_or_else(|| format!("Request failed ({code})"))
}

/// Append an advisory connection hint to a raw transport-error message.
pub(crate) fn connection_error_hint(raw: &str, effective_url: &str, env_hint: &str) -> String {
    format!(
        "{raw}\n  힌트: dcserver가 실행 중이 아닐 수 있습니다 — `agentdesk doctor`로 진단하고, \
         접속 URL(현재: {effective_url})이 맞는지 {env_hint} 환경변수를 확인하세요."
    )
}

#[cfg(test)]
mod connection_hint_tests {
    use super::*;

    #[test]
    fn transport_error_gets_connection_hint() {
        // client.rs path — api_base() honors AGENTDESK_API_URL only.
        let msg = connection_error_hint(
            "Request failed: Network Error: Connection refused (os error 61)",
            "http://127.0.0.1:8791",
            "AGENTDESK_API_URL",
        );
        // Raw error is preserved verbatim …
        assert!(msg.contains("Connection refused"));
        // … then the advisory hint is appended.
        assert!(msg.contains("agentdesk doctor"));
        assert!(msg.contains("AGENTDESK_API_URL"));
        assert!(msg.contains("http://127.0.0.1:8791"));
        // Advisory, not a flat "server is down" assertion.
        assert!(msg.contains("아닐 수 있습니다"));
        // The client path must not mention ADK_API_URL — its api_base()
        // never reads it.
        assert!(!msg.contains("ADK_API_URL(우선)"));
    }

    #[test]
    fn status_error_keeps_server_detail_without_hint() {
        let msg = status_error_message(404, r#"{"error":"card not found"}"#);
        assert!(msg.contains("404"));
        assert!(msg.contains("card not found"));
        // Server answered — no connection hint.
        assert!(!msg.contains("agentdesk doctor"));
        assert!(!msg.contains("AGENTDESK_API_URL"));
    }

    #[test]
    fn status_error_without_body_is_hint_free() {
        let msg = status_error_message(500, "");
        assert!(msg.contains("500"));
        assert!(!msg.contains("agentdesk doctor"));
        assert!(!msg.contains("AGENTDESK_API_URL"));
    }
}

pub(crate) fn get_json(path: &str) -> Result<Value, String> {
    request_json("GET", path, None)
}

fn post_json(path: &str, body: Option<Value>) -> Result<Value, String> {
    let body_string = body.map(|value| value.to_string());
    request_json("POST", path, body_string.as_deref())
}

pub(crate) fn post_json_value(path: &str, body: Value) -> Result<Value, String> {
    post_json(path, Some(body))
}

fn api_call(method: &str, path: &str, body: Option<&str>) -> Result<Value, String> {
    request_json(method, path, body)
}

fn summarize_discord_health(health: &Value) -> String {
    if let Some(providers) = health.get("providers").and_then(Value::as_array) {
        let total = providers.len();
        let connected: Vec<String> = providers
            .iter()
            .filter(|provider| provider.get("connected").and_then(Value::as_bool) == Some(true))
            .filter_map(|provider| provider.get("name").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        let disconnected: Vec<String> = providers
            .iter()
            .filter(|provider| provider.get("connected").and_then(Value::as_bool) != Some(true))
            .filter_map(|provider| provider.get("name").and_then(Value::as_str))
            .map(str::to_string)
            .collect();
        if total == 0 {
            return "no providers registered".to_string();
        }
        if connected.len() == total {
            return format!(
                "{}/{} connected ({})",
                connected.len(),
                total,
                connected.join(", ")
            );
        }
        if disconnected.is_empty() {
            return format!("{}/{} connected", connected.len(), total);
        }
        format!(
            "{}/{} connected, offline: {}",
            connected.len(),
            total,
            disconnected.join(", ")
        )
    } else {
        "standalone health only (no Discord provider data)".to_string()
    }
}

/// Ensure a `status` API response carries the arrays both the text and JSON
/// renderers depend on. Shared by both modes so a malformed/missing payload
/// fails identically (#4372 r1) instead of the JSON path silently masking
/// server garbage as zero counts and exiting 0.
fn validate_status_payload(sessions: &Value) -> Result<(), String> {
    if sessions.get("sessions").and_then(Value::as_array).is_none() {
        return Err("invalid /api/dispatched-sessions response".to_string());
    }
    Ok(())
}

pub fn cmd_status(json: bool) -> Result<(), String> {
    let health = get_json("/api/health")?;
    let sessions = get_json("/api/dispatched-sessions?include_merged=1")?;

    // Validate shape up front so `--json` fails on a malformed payload exactly
    // as text mode does — never mask it as an all-zero success (#4372 r1).
    validate_status_payload(&sessions)?;

    if json {
        print_json(&super::json_output::status(&api_base(), &health, &sessions));
        return Ok(());
    }

    let version = health
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let health_status = health
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            let ok = health.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let db = health.get("db").and_then(Value::as_bool).unwrap_or(false);
            Some(if ok && db { "healthy" } else { "degraded" }.to_string())
        })
        .unwrap_or_else(|| "unknown".to_string());
    let sessions_list = sessions
        .get("sessions")
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid /api/dispatched-sessions response".to_string())?;
    let (total_sessions, working_sessions) = super::json_output::session_tallies(sessions_list);
    println!("AgentDesk Status");
    println!("  Base URL: {}", api_base());
    println!("  Server: {} (v{})", health_status, version);
    println!("  Discord: {}", summarize_discord_health(&health));
    println!(
        "  Sessions: {} total, {} working",
        total_sessions, working_sessions
    );
    Ok(())
}

/// Resolve a `cluster.lease_ttl_secs`-shaped staleness budget for treating a
/// worker_node row as offline. Falls back to the `/api/cluster/nodes`
/// response, then to a conservative 60 s default.
fn cluster_lease_ttl_secs(cluster_meta: Option<&Value>) -> u64 {
    cluster_meta
        .and_then(|meta| meta.get("lease_ttl_secs"))
        .and_then(Value::as_u64)
        .filter(|secs| *secs > 0)
        .unwrap_or(60)
}

fn human_age_seconds(secs: i64) -> String {
    if secs < 0 {
        return "future".to_string();
    }
    let secs = secs as u64;
    if secs < 60 {
        return format!("{secs}s");
    }
    let minutes = secs / 60;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    if hours < 48 {
        let leftover_min = minutes % 60;
        if leftover_min == 0 {
            return format!("{hours}h");
        }
        return format!("{hours}h{leftover_min}m");
    }
    let days = hours / 24;
    format!("{days}d")
}

fn iso_age(timestamp: Option<&str>) -> String {
    let Some(ts) = timestamp else {
        return "-".to_string();
    };
    let parsed = chrono::DateTime::parse_from_rfc3339(ts);
    match parsed {
        Ok(parsed) => {
            let now = chrono::Utc::now();
            let secs = now
                .signed_duration_since(parsed.with_timezone(&chrono::Utc))
                .num_seconds();
            human_age_seconds(secs)
        }
        Err(_) => "-".to_string(),
    }
}

fn cmd_health_collect() -> Result<Value, String> {
    let health = get_json("/api/health")?;
    // Best-effort: cluster endpoint may be unavailable when PG is offline;
    // we surface that as a warning rather than aborting the whole command.
    let cluster = get_json("/api/cluster/nodes").ok();

    // Pick out the local node from cluster — best effort match on hostname.
    let local_node = cluster
        .as_ref()
        .and_then(|value| value.get("nodes"))
        .and_then(Value::as_array)
        .and_then(|nodes| {
            let host = crate::services::platform::hostname_short();
            nodes
                .iter()
                .find(|node| node.get("hostname").and_then(Value::as_str) == Some(host.as_str()))
                .cloned()
        });

    Ok(serde_json::json!({
        "health": health,
        "local_node": local_node,
    }))
}

pub fn cmd_health(json_output: bool) -> Result<(), String> {
    let snapshot = cmd_health_collect()?;
    if json_output {
        print_json(&snapshot);
        return Ok(());
    }

    let health = snapshot.get("health").cloned().unwrap_or(Value::Null);
    let local = snapshot.get("local_node").cloned().unwrap_or(Value::Null);

    let version = health
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let status = health
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if health.get("ok").and_then(Value::as_bool) == Some(true) {
                "healthy"
            } else {
                "unknown"
            }
        });
    let fully_recovered = health
        .get("fully_recovered")
        .and_then(Value::as_bool)
        .map(|b| if b { "yes" } else { "no" })
        .unwrap_or("?");
    let degraded_reasons: Vec<String> = health
        .get("degraded_reasons")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();

    let pid = local
        .get("process_id")
        .and_then(Value::as_i64)
        .map(|p| p.to_string())
        .unwrap_or_else(|| "-".to_string());
    let started_at = local.get("started_at").and_then(Value::as_str);
    let last_heartbeat_at = local.get("last_heartbeat_at").and_then(Value::as_str);
    let instance_id = local
        .get("instance_id")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let role = node_role_name(&local);
    let active_dispatches = local
        .get("active_dispatch_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    println!("AgentDesk Health");
    println!("  Base URL    : {}", api_base());
    println!("  Server      : {status} (v{version})  fully_recovered={fully_recovered}");
    if !degraded_reasons.is_empty() {
        println!("  Degraded    : {}", degraded_reasons.join(", "));
    }
    println!("  Discord     : {}", summarize_discord_health(&health));
    println!(
        "  Cluster node: {instance_id}  role={role}  pid={pid}  active_dispatch={active_dispatches}"
    );
    println!(
        "  Started     : {}  ({} ago)",
        started_at.unwrap_or("-"),
        iso_age(started_at)
    );
    println!(
        "  Heartbeat   : {}  ({} ago)",
        last_heartbeat_at.unwrap_or("-"),
        iso_age(last_heartbeat_at)
    );
    if local.is_null() {
        println!(
            "  Note        : local worker_node row not found — cluster heartbeat may be disabled."
        );
    }
    Ok(())
}

/// Display canonical roles while accepting both registry generations.
fn node_role_name(node: &Value) -> &str {
    let raw = node
        .get("effective_role")
        .and_then(Value::as_str)
        .or_else(|| node.get("role").and_then(Value::as_str))
        .unwrap_or("-");
    raw.parse::<crate::config::ClusterRole>()
        .map(crate::config::ClusterRole::as_str)
        .unwrap_or(raw)
}

/// `agentdesk agents`
pub fn cmd_agents() -> Result<(), String> {
    let value = get_json("/api/agents")?;
    print_json(&value);
    Ok(())
}

/// `agentdesk diag <agent_id_or_channel_id>`
pub fn cmd_diag(identifier: &str, json_output: bool) -> Result<(), String> {
    let identifier = identifier.trim();
    if identifier.is_empty() {
        return Err("identifier must not be empty".to_string());
    }

    let encoded_identifier = super::utils::encode_url_component(identifier);
    let value = get_json(&format!("/api/agents/diag/{encoded_identifier}"))?;
    if json_output {
        print_json(&value);
        return Ok(());
    }

    let target = value
        .get("agent_name")
        .and_then(Value::as_str)
        .or_else(|| value.get("agent_id").and_then(Value::as_str))
        .unwrap_or(identifier);
    let visual_status = value
        .get("visual_status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    println!("{target}: {visual_status}");

    for key in [
        "provider",
        "session_key",
        "status",
        "last_tool_elapsed_secs",
        "active_children",
        "oldest_child_spawned_at",
        // #1671 — observability fields lifted from the watcher-state
        // endpoint so a single `diag` call surfaces stall fingerprints.
        "relay_stall_state",
        "inflight_age_secs",
        "pending_queue_depth",
        "task_notification_kind",
    ] {
        if let Some(value) = value.get(key).filter(|value| !value.is_null()) {
            println!("{key}: {}", render_diag_value(value));
        }
    }

    if let Some(last_tool) = value.get("last_tool").filter(|value| !value.is_null()) {
        println!("last_tool: {}", render_diag_value(last_tool));
    }
    if let Some(loop_suspicion) = value.get("recent_loop_suspicion") {
        println!(
            "recent_loop_suspicion: {}",
            render_diag_value(loop_suspicion)
        );
    }

    Ok(())
}

fn render_diag_value(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

/// `agentdesk config get`
pub fn cmd_config_get() -> Result<(), String> {
    let value = get_json("/api/settings/runtime-config")?;
    let effective = runtime_config_payload(value)?;
    print_json(&effective);
    Ok(())
}

/// `agentdesk config set <json>`
pub fn cmd_config_set(json_str: &str) -> Result<(), String> {
    let body: Value = serde_json::from_str(json_str).map_err(|e| format!("Invalid JSON: {e}"))?;
    let normalized = runtime_config_payload(body)?;
    let payload = normalized.to_string();
    let value = request_json("PUT", "/api/settings/runtime-config", Some(&payload))?;
    print_json(&value);
    Ok(())
}

/// `agentdesk config audit [--dry-run]`
pub async fn cmd_config_audit(dry_run: bool) -> Result<(), String> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| "Failed to resolve AGENTDESK_ROOT_DIR".to_string())?;

    if !dry_run {
        crate::runtime_layout::ensure_runtime_layout(&root)?;
    }

    let loaded = crate::services::discord_config_audit::load_runtime_config(&root)?;
    let outcome =
        crate::services::discord_config_audit::audit_runtime_config(&root, loaded, dry_run).await?;
    print_json(&serde_json::to_value(outcome.report).map_err(|err| err.to_string())?);
    Ok(())
}

/// `agentdesk config sync-mcp`
pub fn cmd_config_sync_mcp() -> Result<(), String> {
    let root = crate::config::runtime_root()
        .ok_or_else(|| "Failed to resolve AGENTDESK_ROOT_DIR".to_string())?;
    crate::runtime_layout::ensure_runtime_layout(&root)?;
    let loaded = crate::services::discord_config_audit::load_runtime_config(&root)?;
    let config = loaded.config;

    let mut providers = Vec::new();
    let mut failures = Vec::new();
    for (provider, result) in [
        (
            "codex",
            crate::services::mcp_config::sync_codex_mcp_servers(&config),
        ),
        (
            "antigravity",
            crate::services::mcp_config::sync_antigravity_mcp_servers(&config),
        ),
    ] {
        match result {
            Ok(()) => providers.push(serde_json::json!({
                "provider": provider,
                "ok": true,
            })),
            Err(error) => {
                failures.push(provider.to_string());
                providers.push(serde_json::json!({
                    "provider": provider,
                    "ok": false,
                    "error": error,
                }));
            }
        }
    }

    print_json(&serde_json::json!({
        "ok": failures.is_empty(),
        "config_path": loaded.path,
        "providers": providers,
    }));

    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("MCP sync failed for {}", failures.join(", ")))
    }
}

/// `agentdesk api <method> <path> [body]`
pub fn cmd_api(method: &str, path: &str, body: Option<&str>) -> Result<(), String> {
    let value = api_call(method, path, body)?;
    print_json(&value);
    Ok(())
}

/// `agentdesk deploy`
///
/// Build the workspace for release and promote directly to release.
pub fn cmd_deploy() -> Result<(), String> {
    let workspace = crate::config::runtime_root()
        .and_then(|r| {
            let ws = r.parent()?.join("workspaces/agentdesk");
            if ws.exists() { Some(ws) } else { None }
        })
        .ok_or("Cannot find workspace directory")?;

    println!("=== Step 1: Build workspace for release ===");
    let build_status = std::process::Command::new("bash")
        .arg("-c")
        .arg("./scripts/build-release.sh")
        .current_dir(&workspace)
        .status()
        .map_err(|e| format!("build-release failed: {e}"))?;
    if !build_status.success() {
        return Err("build-release.sh failed".to_string());
    }

    println!("\n=== Step 2: Deploy to release ===");
    let deploy_status = std::process::Command::new("bash")
        .arg("-c")
        .arg("AGENTDESK_REL_PORT=8791 ./scripts/deploy-release.sh --skip-review")
        .current_dir(&workspace)
        .status()
        .map_err(|e| format!("deploy-release failed: {e}"))?;
    if !deploy_status.success() {
        return Err("deploy-release.sh failed".to_string());
    }

    println!("✅ Deploy complete — release runtime updated");
    Ok(())
}

#[cfg(test)]
mod health_compare_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_status_payload_rejects_missing_arrays() {
        let sessions = json!({"sessions": []});
        // Well-formed payload passes in both modes.
        assert!(validate_status_payload(&sessions).is_ok());
        // Missing `sessions` array → error (so `status --json` fails, exits
        // nonzero via exit_for_json_cli, instead of masking it as zero counts).
        let err = validate_status_payload(&json!({})).unwrap_err();
        assert!(err.contains("dispatched-sessions"), "got: {err}");
    }

    #[test]
    fn machine_role_display_uses_effective_role_and_accepts_legacy_names() {
        for (raw, expected) in [
            ("leader", "hub"),
            ("hub", "hub"),
            ("worker", "runner"),
            ("runner", "runner"),
            ("standby", "standby"),
        ] {
            let node = serde_json::json!({"role":"hub", "effective_role":raw});
            assert_eq!(node_role_name(&node), expected);
        }
        assert_eq!(
            node_role_name(&serde_json::json!({"role":"worker"})),
            "runner"
        );
        assert_eq!(node_role_name(&serde_json::json!({})), "-");
    }

    #[test]
    fn cluster_lease_ttl_secs_handles_missing_and_zero_values() {
        assert_eq!(cluster_lease_ttl_secs(None), 60);
        assert_eq!(
            cluster_lease_ttl_secs(Some(&json!({"lease_ttl_secs": 0}))),
            60
        );
        assert_eq!(
            cluster_lease_ttl_secs(Some(&json!({"lease_ttl_secs": 42}))),
            42
        );
    }
}

#[cfg(test)]
mod snapshot_reader_tests;
