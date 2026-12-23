//! Claude's explicit launch window and the conservative AgentDesk TUI trigger bound.

use std::process::Command;

const CLAUDE_AUTO_COMPACT_MIN_TOKENS: u64 = 100_000;
pub(crate) const CLAUDE_AUTO_COMPACT_MAX_TOKENS: u64 = 1_000_000;
pub(crate) const CLAUDE_AUTO_COMPACT_WINDOW_ENV: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// Resolve the operator's absolute window, leaving an unset value to Claude Code.
pub(crate) fn configured_launch_auto_compact_window() -> Option<u64> {
    let configured = crate::config::runtime_config()
        .runtime
        .context_compact_window_claude;
    configured.map(|window| {
        window.clamp(
            CLAUDE_AUTO_COMPACT_MIN_TOKENS,
            CLAUDE_AUTO_COMPACT_MAX_TOKENS,
        )
    })
}

/// Render an isolation fence for shell-based launches. An inherited absolute
/// Claude window is never valid unless this launch resolved a fresh value.
pub(crate) fn append_auto_compact_window_shell_env(output: &mut String, window: Option<u64>) {
    output.push_str("unset ");
    output.push_str(CLAUDE_AUTO_COMPACT_WINDOW_ENV);
    output.push('\n');
    if let Some(window) = window {
        output.push_str("export ");
        output.push_str(CLAUDE_AUTO_COMPACT_WINDOW_ENV);
        output.push('=');
        output.push_str(&window.to_string());
        output.push('\n');
    }
}

/// Apply the same isolation fence to direct process launches.
pub(crate) fn apply_auto_compact_window_to_command(command: &mut Command, window: Option<u64>) {
    command.env_remove(CLAUDE_AUTO_COMPACT_WINDOW_ENV);
    if let Some(window) = window {
        command.env(CLAUDE_AUTO_COMPACT_WINDOW_ENV, window.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_compact_environment_helpers_always_scrub_before_optionally_exporting() {
        use std::ffi::OsStr;

        let mut disabled_shell = String::new();
        append_auto_compact_window_shell_env(&mut disabled_shell, None);
        assert_eq!(disabled_shell, "unset CLAUDE_CODE_AUTO_COMPACT_WINDOW\n");

        let mut enabled_shell = String::new();
        append_auto_compact_window_shell_env(&mut enabled_shell, Some(700_000));
        assert_eq!(
            enabled_shell,
            "unset CLAUDE_CODE_AUTO_COMPACT_WINDOW\nexport CLAUDE_CODE_AUTO_COMPACT_WINDOW=700000\n"
        );

        let mut disabled_command = Command::new("claude");
        disabled_command.env(CLAUDE_AUTO_COMPACT_WINDOW_ENV, "stale");
        apply_auto_compact_window_to_command(&mut disabled_command, None);
        assert!(disabled_command.get_envs().any(|(key, value)| {
            key == OsStr::new(CLAUDE_AUTO_COMPACT_WINDOW_ENV) && value.is_none()
        }));

        let mut enabled_command = Command::new("claude");
        enabled_command.env(CLAUDE_AUTO_COMPACT_WINDOW_ENV, "stale");
        apply_auto_compact_window_to_command(&mut enabled_command, Some(700_000));
        assert!(enabled_command.get_envs().any(|(key, value)| {
            key == OsStr::new(CLAUDE_AUTO_COMPACT_WINDOW_ENV) && value == Some(OsStr::new("700000"))
        }));
    }
}
