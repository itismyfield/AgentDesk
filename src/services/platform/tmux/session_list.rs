use std::process::Output;
use std::time::Duration;

use super::{tmux_command, tmux_output, validate_target, wait_for_tmux_output};

const LIST_ARGS: [&str; 3] = ["list-sessions", "-F", "#{session_name}"];

/// List all tmux session names.
pub fn list_session_names() -> Result<Vec<String>, String> {
    let output = tmux_output(LIST_ARGS).map_err(|e| format!("tmux list-sessions failed: {e}"))?;
    session_names(output)
}

/// List sessions with a deadline enforced by the process wait.
pub(crate) fn list_session_names_with_timeout(timeout: Duration) -> Result<Vec<String>, String> {
    let mut command = tmux_command().map_err(|e| format!("tmux list-sessions failed: {e}"))?;
    command.args(LIST_ARGS);
    session_names(wait_for_tmux_output(
        command,
        timeout,
        "tmux list-sessions",
    )?)
}

fn session_names(output: Output) -> Result<Vec<String>, String> {
    if !output.status.success() {
        return Err("tmux list-sessions returned non-zero".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|name| !name.is_empty() && validate_target(name).is_ok())
        .map(str::to_owned)
        .collect())
}
