use std::process::Output;

use super::{EnumeratedSession, tmux_output, validate_target};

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

pub(super) fn parse_panes(stdout: &[u8]) -> Vec<EnumeratedSession> {
    let mut sessions = Vec::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        let mut parts = line.splitn(3, '|').map(str::trim);
        let name = parts.next().unwrap_or_default();
        if name.is_empty() || validate_target(name).is_err() {
            continue;
        }
        sessions.push(EnumeratedSession {
            session_name: name.to_owned(),
            pane_current_command: parts.next().unwrap_or_default().to_owned(),
            pane_pid: parts.next().and_then(|pid| pid.parse().ok()).unwrap_or(0),
        });
    }
    sessions
}
