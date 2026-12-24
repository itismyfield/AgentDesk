//! Hooks and channel launch choices share the single session settings payload.
use super::{HookBundleConfig, hook_relay_command, render_claude_hook_settings, session_state};
use serde_json::Value;
use std::path::Path;

pub fn write_claude_launch_settings(
    path: &Path,
    config: &HookBundleConfig,
    fast_mode: Option<bool>,
    ultracode: Option<bool>,
    code_mode: Option<bool>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create hook settings dir {}: {error}", parent.display()))?;
    }
    let mut settings = render_claude_hook_settings(config);
    if let Some(object) = settings.as_object_mut() {
        for (key, value) in [("fastMode", fast_mode), ("ultracode", ultracode)] {
            if let Some(value) = value {
                object.insert(key.into(), Value::Bool(value));
            }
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
