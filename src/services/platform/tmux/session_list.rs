use std::process::Output;

use super::{tmux_output, validate_target};

const LIST_ARGS: [&str; 3] = ["list-sessions", "-F", "#{session_name}"];

/// List all tmux session names.
pub fn list_session_names() -> Result<Vec<String>, String> {
    let output = tmux_output(LIST_ARGS).map_err(|e| format!("tmux list-sessions failed: {e}"))?;
    session_names(output)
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

pub(super) fn pane_output() -> Result<Vec<u8>, String> {
    const FORMAT: &str = "#{session_name}|#{pane_current_command}|#{pane_pid}";
    let failed = |e| format!("tmux list-sessions failed: {e}");
    let mut command = super::tmux_command().map_err(failed)?;
    command.args(["list-sessions", "-F", FORMAT]);
    command.env("LC_ALL", "C");
    super::instance_scope::validate_command(&command).map_err(failed)?;
    #[cfg(unix)]
    let context = super::session_inventory::Namespace::capture(&command, None);
    let out = command.output().map_err(failed)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    #[cfg(unix)]
    if context.absence(&out).is_some() {
        return Ok(Vec::new());
    }
    Err("tmux list-sessions returned non-zero".to_string())
}
