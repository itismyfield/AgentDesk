use super::{
    HookBundleConfig, PERMISSION_TIMEOUT_SECS, hook_relay_command, render_claude_hook_settings,
    session_state,
};
use serde_json::Value;
use std::path::Path;

pub fn write_claude_launch_settings(
    path: &Path,
    config: &HookBundleConfig,
    fast_mode: Option<bool>,
    ultracode: Option<bool>,
    code_mode: Option<bool>,
    channel: bool,
    ask_permission: bool,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create hook settings dir {}: {error}", parent.display()))?;
    }
    let mut settings = render_claude_hook_settings(config);
    if ask_permission {
        settings["permissions"]["ask"] = serde_json::json!(["Bash(printf adk-card-check)"]);
    }
    if channel {
        settings["showThinkingSummaries"] = Value::Bool(true);
        settings["hooks"]["PermissionRequest"][0]["hooks"][0]["timeout"] =
            PERMISSION_TIMEOUT_SECS.into();
    }
    settings["fastMode"] = Value::Bool(fast_mode.unwrap_or(false));
    if let Some(enabled) = ultracode {
        settings["ultracode"] = Value::Bool(enabled);
        if enabled && let Value::String(command) = &mut settings["statusLine"]["command"] {
            command.push_str(" ultracode");
        }
    }
    settings["env"][session_state::RELAY_ENV] =
        Value::String(hook_relay_command(config, "SessionState"));
    if let Some(enabled) = code_mode {
        settings["env"]["CLAUDE_CODE_EXPERIMENTAL_CODE_MODE"] =
            Value::String(if enabled { "1" } else { "0" }.into());
    }
    let rendered = serde_json::to_string_pretty(&settings)
        .map_err(|error| format!("render hook settings: {error}"))?;
    std::fs::write(path, rendered)
        .map_err(|error| format!("write hook settings {}: {error}", path.display()))
}
