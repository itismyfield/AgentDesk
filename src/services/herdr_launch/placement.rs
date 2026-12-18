use super::policy::HerdrLaunchEndpoint;
use crate::config::runtime_root;
use crate::db::dispatched_sessions::hosted_execution::{HostedLocation, HostedOwner, SourceRef};
use crate::services::session_host::HostKind;
use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
use std::path::Path;

pub(super) fn verify_parent(
    owner: &HostedOwner,
    endpoint: &HerdrLaunchEndpoint,
    parent: u64,
) -> Result<(), String> {
    let channel = owner.channel_id.parse::<u64>().map_err(|e| e.to_string())?;
    if !matches!(owner.provider.as_str(), "claude" | "codex")
        || parent == 0
        || channel == parent
        || !matches!(parent_policy(channel),
            PolicyHost::Herdr { via_parent: Some(id), endpoint: current }
                if id == parent && current.key == endpoint.config_key
                    && current.execution_node == endpoint.execution_node
                    && current.herdr_session == endpoint.herdr_session
                    && current.socket_path == Path::new(&endpoint.socket_addr))
        || endpoint.execution_node != owner.owner_node
        || crate::config::session_hosts::local_node().as_ref() != Some(&owner.owner_node)
        || runtime_root().as_deref() != Some(Path::new(&owner.runtime_root))
    {
        return Err("child execution owner or parent changed".into());
    }
    Ok(())
}

pub(super) fn pane_location(endpoint: &HerdrLaunchEndpoint, pane_id: String) -> HostedLocation {
    HostedLocation {
        host: HostKind::Herdr.as_str().to_string(),
        execution_node: endpoint.execution_node.clone(),
        endpoint_config_key: endpoint.config_key.clone(),
        socket_addr: endpoint.socket_addr.clone(),
        named_session: endpoint.herdr_session.clone(),
        pane_id,
    }
}

pub(super) fn source_ref(owner: &HostedOwner, nonce: &str) -> SourceRef {
    SourceRef {
        runtime_root: owner.runtime_root.clone(),
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        execution_nonce: nonce.to_string(),
        initial_source: None,
        baseline_event_seq: None,
    }
}
