use super::policy::HerdrLaunchEndpoint;
use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
use std::path::Path;

pub(super) fn verify_parent(
    channel: u64,
    endpoint: &HerdrLaunchEndpoint,
    parent: u64,
) -> Result<(), String> {
    if parent == 0
        || channel == parent
        || !matches!(parent_policy(channel),
            PolicyHost::Hosted { via_parent: Some(id), endpoint: current }
                if id == parent && current.key == endpoint.config_key
                    && current.execution_node == endpoint.execution_node
                    && current.herdr_session == endpoint.herdr_session
                    && current.socket_path == Path::new(&endpoint.socket_addr))
        || crate::config::session_hosts::local_node().as_ref() != Some(&endpoint.execution_node)
    {
        return Err("child execution owner or parent changed".into());
    }
    Ok(())
}
