//! Read-only host policy observations. These values grant no execution or teardown authority.

use crate::services::session_host::{
    HostKind, HostKindMarker, HostLiveness, read_host_kind_marker,
};

/// A provider-auth login target: only the auth namespace with no other host's marker.
pub fn auth_login_refusal(tmux_name: &str) -> Option<String> {
    if !tmux_name.starts_with("adk-login-") {
        return Some(format!("{tmux_name} is not a provider-auth login session"));
    }
    match read_host_kind_marker(tmux_name) {
        HostKindMarker::Absent => None,
        _ => Some(format!(
            "unexpected host marker for provider-auth login session {tmux_name}"
        )),
    }
}

/// Each caller observes the current live switch before its own operation.
pub fn terminate_enabled() -> bool {
    crate::config_live_reload::current()
        .is_some_and(|config| config.runtime.herdr_terminate_enabled == Some(true))
}

/// Only an explicit process marker answers: no direct child process is hosted any more.
pub fn historical_execution_liveness(name: &str) -> Option<HostLiveness> {
    (read_host_kind_marker(name) == HostKindMarker::Known(HostKind::Process))
        .then_some(HostLiveness::DeadOrAbsent)
}
