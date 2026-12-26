//! Read-only host policy observations. These values grant no execution or teardown authority.

use crate::config::session_hosts::{idle_cleanup_threshold, local_node};
use crate::services::session_host::{
    HostKindMarker, herdr_host::HostedIdlePolicy, read_host_kind_marker, registry::execution_host,
};

pub const HOSTED_IDLE_POLICY: HostedIdlePolicy = HostedIdlePolicy {
    local_execution_enabled: |record| {
        terminate_enabled()
            && local_node().as_deref() == Some(&record.owner.owner_node)
            && execution_host(record).is_some()
    },
    minimum_idle_minutes: || idle_cleanup_threshold().minutes(),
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
