//! The boot-configured user_default endpoint of a channel.

use crate::config::session_hosts::{self, EndpointMode};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host::thread_host::{
    PolicyHost, current_execution_cached, parent_policy,
};

/// This pure guard precedes custom-ID parsing, command policy and every store lookup.
pub fn endpoint(destination: u64) -> Option<HerdrLaunchEndpoint> {
    let PolicyHost::Hosted {
        endpoint,
        via_parent,
    } = parent_policy(destination)
    else {
        return None;
    };
    if via_parent.is_some() && current_execution_cached(destination).endpoint()? != endpoint {
        return None;
    }
    let channel = via_parent.unwrap_or(destination);
    session_hosts::with_boot(|boot| {
        let boot = boot?;
        let mapped = boot.herdr_endpoint(channel);
        let mapped = mapped.filter(|mapped| mapped.host == endpoint.host)?;
        let configured = boot.config().herdr.endpoints.get(&mapped.key)?;
        (configured.mode == EndpointMode::UserDefault).then(|| HerdrLaunchEndpoint {
            execution_node: mapped.execution_node.clone(),
            config_key: mapped.key.clone(),
            socket_addr: mapped.socket_path.to_string_lossy().into_owned(),
            herdr_session: mapped.herdr_session.clone(),
        })
    })
}
