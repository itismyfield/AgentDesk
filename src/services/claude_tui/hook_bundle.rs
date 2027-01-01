use crate::config::test_instance::environment::LoginRelay;

use serde_json::{Value, json};

mod launch_settings;
pub(super) mod session_state;
pub mod statusline;
pub use launch_settings::write_claude_launch_settings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookBundleConfig {
    pub endpoint: String,
    pub provider: String,
    pub session_id: String,
    pub agentdesk_exe: String,
}

const PERMISSION_TIMEOUT_SECS: u64 = 86400;

const SHARED_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
];

pub(super) fn guide_event(provider: &str, event: &str, payload: &Value) -> bool {
    matches!(provider, "claude" | "codex")
        && (event == "SessionStart" && payload["source"] == "compact"
            || event == "UserPromptSubmit")
        && payload["session_id"].is_string()
        && !payload["agent_id"].is_string()
        && !payload["agent_transcript_path"].is_string()
}

pub fn render_claude_hook_settings(config: &HookBundleConfig) -> Value {
    let mut hooks = serde_json::Map::new();
    let claude_only = [
        "StopFailure",
        "PostToolUseFailure",
        "PermissionDenied",
        "Notification",
        "SubagentStop",
    ];
    for event in SHARED_HOOK_EVENTS.iter().copied().chain(claude_only) {
        let hook = json!({
            "type": "command",
            "command": hook_relay_command(config, event),
            "timeout": 5
        });
        let mut matcher = json!({"hooks": [hook]});
        if matches!(
            event,
            "PreToolUse"
                | "PermissionRequest"
                | "PermissionDenied"
                | "PostToolUse"
                | "PostToolUseFailure"
        ) {
            matcher["matcher"] = json!("*");
        }
        hooks.insert(event.to_string(), json!([matcher]));
    }

    statusline::hook_settings(config, hooks)
}

pub fn render_codex_hook_config_override(config: &HookBundleConfig) -> String {
    let events = SHARED_HOOK_EVENTS.iter().map(|&event| {
        let matcher = match event {
            "SessionStart" => r#"matcher="startup|resume|clear|compact","#,
            "PreToolUse" | "PermissionRequest" | "PostToolUse" => r#"matcher="*","#,
            _ => "",
        };
        let command = toml_edit::Value::from(relay_command(config, event, LoginRelay::Codex));
        let timeout = if event == "PermissionRequest" { PERMISSION_TIMEOUT_SECS } else { 5 };
        format!(r#"{event}=[{{{matcher}hooks=[{{type="command",command={command},timeout={timeout},statusMessage="AgentDesk {event} hook relay",async=false}}]}}]"#)
    }).collect::<Vec<_>>();
    format!("hooks={{{}}}", events.join(","))
}

pub fn codex_hook_config_overrides(config: &HookBundleConfig) -> Vec<String> {
    vec![
        "features.hooks=true".to_string(),
        render_codex_hook_config_override(config),
    ]
}

fn hook_relay_command(config: &HookBundleConfig, event: &str) -> String {
    relay_command(config, event, LoginRelay::Claude)
}

fn relay_command(config: &HookBundleConfig, event: &str, relay: LoginRelay) -> String {
    let session = match relay {
        LoginRelay::Codex if config.provider.trim().eq_ignore_ascii_case("codex") => {
            "agentdesk-codex-hook-relay"
        }
        _ => &config.session_id,
    };
    relay.command(
        &config.agentdesk_exe,
        &config.endpoint,
        &config.provider,
        event,
        session,
        shell_quote,
    )
}

fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':' | '='))
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', r#"'\''"#))
}
