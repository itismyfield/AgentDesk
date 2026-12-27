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

pub fn render_claude_hook_settings(config: &HookBundleConfig) -> Value {
    let mut hooks = serde_json::Map::new();
    let claude_only = [
        "StopFailure",
        "PostToolUseFailure",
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
            "PreToolUse" | "PermissionRequest" | "PostToolUse" | "PostToolUseFailure"
        ) {
            matcher["matcher"] = json!("*");
        }
        hooks.insert(event.to_string(), json!([matcher]));
    }

    statusline::hook_settings(config, hooks)
}

pub fn render_codex_hook_config_override(config: &HookBundleConfig) -> String {
    let mut rendered = String::from("hooks={");
    let mut first_event = true;
    for event in SHARED_HOOK_EVENTS {
        if !first_event {
            rendered.push(',');
        }
        first_event = false;
        rendered.push_str(event);
        rendered.push_str("=[");
        let matchers = codex_event_matchers(event);
        let mut first_group = true;
        for matcher in &matchers {
            if !first_group {
                rendered.push(',');
            }
            first_group = false;
            rendered.push('{');
            if let Some(matcher_value) = matcher {
                rendered.push_str("matcher = ");
                rendered.push_str(&toml_string(matcher_value));
                rendered.push(',');
            }
            rendered.push_str("hooks=[{type=\"command\",command=");
            rendered.push_str(&toml_string(&codex_hook_relay_command(config, event)));
            rendered.push_str(",timeout=5,statusMessage=");
            rendered.push_str(&toml_string(&format!("AgentDesk {event} hook relay")));
            rendered.push_str(",async=false}]}");
        }
        rendered.push(']');
    }
    rendered.push('}');
    rendered
}

pub fn codex_hook_config_overrides(config: &HookBundleConfig) -> Vec<String> {
    vec![
        "features.hooks=true".to_string(),
        render_codex_hook_config_override(config),
    ]
}

fn hook_relay_command(config: &HookBundleConfig, event: &str) -> String {
    LoginRelay::Claude.command(
        &config.agentdesk_exe,
        &config.endpoint,
        &config.provider,
        event,
        &config.session_id,
        shell_quote,
    )
}

fn codex_hook_relay_command(config: &HookBundleConfig, event: &str) -> String {
    LoginRelay::Codex.command(
        &config.agentdesk_exe,
        &config.endpoint,
        &config.provider,
        event,
        codex_hook_command_session_id(config),
        shell_quote,
    )
}

fn codex_hook_command_session_id(config: &HookBundleConfig) -> &str {
    if config.provider.trim().eq_ignore_ascii_case("codex") {
        "agentdesk-codex-hook-relay"
    } else {
        config.session_id.as_str()
    }
}

fn codex_event_matchers(event: &str) -> Vec<Option<&'static str>> {
    match event {
        "SessionStart" => vec![Some("startup"), Some("resume"), Some("clear")],
        "PreToolUse" | "PermissionRequest" | "PostToolUse" => vec![Some("*")],
        _ => vec![None],
    }
}

fn toml_string(value: &str) -> String {
    let escaped = value
        .chars()
        .flat_map(|ch| match ch {
            '\\' => "\\\\".chars().collect::<Vec<_>>(),
            '"' => "\\\"".chars().collect::<Vec<_>>(),
            '\n' => "\\n".chars().collect::<Vec<_>>(),
            '\r' => "\\r".chars().collect::<Vec<_>>(),
            '\t' => "\\t".chars().collect::<Vec<_>>(),
            other => vec![other],
        })
        .collect::<String>();
    format!("\"{escaped}\"")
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
