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
