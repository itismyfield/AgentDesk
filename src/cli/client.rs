use crate::config;
use serde_json::Value;

pub(super) mod transport;
pub use transport::cmd_api;
pub(crate) use transport::get_json_at;
use transport::request_json;
pub(crate) use transport::{LOCAL_POST_READ, get_local_with, post_local_with};
pub(crate) use transport::{LocalPostError, post_local};
pub(crate) use transport::{post_full, post_json_local_at};
pub fn api_base() -> String {
    if let Ok(url) = std::env::var("AGENTDESK_API_URL") {
        return url.trim_end_matches('/').to_string();
    }
    let cfg = config::runtime_config();
    cfg.server.local_base_url()
}

fn agent() -> ureq::Agent {
    ureq::Agent::new()
}

fn auth_token() -> Option<String> {
    let cfg = config::runtime_config();
    cfg.server.auth_token.clone()
}

pub(super) fn print_json(value: &Value) {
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

fn status_error_message(code: u16, body: &str) -> String {
    parse_error_message(body)
        .map(|msg| format!("Request failed ({code}): {msg}"))
        .unwrap_or_else(|| format!("Request failed ({code})"))
}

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
        let msg = connection_error_hint(
            "Request failed: Network Error: Connection refused (os error 61)",
            "http://127.0.0.1:8791",
            "AGENTDESK_API_URL",
        );
        assert!(msg.contains("Connection refused"));
        assert!(msg.contains("agentdesk doctor"));
        assert!(msg.contains("AGENTDESK_API_URL"));
        assert!(msg.contains("http://127.0.0.1:8791"));
        assert!(msg.contains("아닐 수 있습니다"));
        assert!(!msg.contains("ADK_API_URL(우선)"));
    }

    #[test]
    fn status_error_keeps_server_detail_without_hint() {
        let msg = status_error_message(404, r#"{"error":"card not found"}"#);
        assert!(msg.contains("404"));
        assert!(msg.contains("card not found"));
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

fn post_json(path: &str, body: Option<Value>) -> Result<Value, String> {
    let body_string = body.map(|value| value.to_string());
    request_json("POST", path, body_string.as_deref())
}

pub(crate) fn post_json_value(path: &str, body: Value) -> Result<Value, String> {
    post_json(path, Some(body))
}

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
            "claude",
            crate::services::mcp_config::sync_claude_mcp_servers(&config),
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

#[cfg(test)]
mod snapshot_reader_tests;
