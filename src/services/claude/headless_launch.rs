use super::{
    Command, LaunchEffort, append_claude_mcp_config_arg, apply_auto_compact_window_to_command,
    configured_launch_auto_compact_window,
};

pub(super) fn args(
    dispatch_type: Option<&str>,
    fast_mode: Option<bool>,
    model: Option<&str>,
    system_prompt: Option<&str>,
    effort: LaunchEffort<'_>,
) -> Vec<String> {
    let mut args = [
        "-p",
        "--dangerously-skip-permissions",
        "--verbose",
        "--output-format",
        "stream-json",
    ]
    .map(String::from)
    .to_vec();
    append_claude_mcp_config_arg(&mut args, dispatch_type);
    let mut settings = serde_json::Map::new();
    if let Some(fast_mode) = fast_mode {
        settings.insert("fastMode".into(), fast_mode.into());
    }
    if let Some(ultracode) = effort.ultracode() {
        settings.insert("ultracode".into(), ultracode.into());
    }
    if !settings.is_empty() {
        args.extend([
            "--settings".into(),
            serde_json::Value::Object(settings).to_string(),
        ]);
    }
    if let Some(model) = model {
        args.extend(["--model".into(), model.into()]);
    }
    if let Some(prompt) = system_prompt {
        args.extend(["--append-system-prompt".into(), prompt.into()]);
    }
    effort.append_args(&mut args);
    args
}

pub(super) fn apply_command_env(command: &mut Command, effort: LaunchEffort<'_>) {
    effort.apply_command_env(command);
    apply_auto_compact_window_to_command(command, configured_launch_auto_compact_window());
}

#[cfg(all(test, unix))]
mod tests;
