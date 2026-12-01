//! The boot-configured user_default endpoint of a channel.

use crate::config::session_hosts::{self, EndpointMode};
use crate::services::herdr_launch::HerdrLaunchEndpoint;

/// This pure guard precedes custom-ID parsing, command policy and every store lookup.
pub fn endpoint(channel: u64) -> Option<HerdrLaunchEndpoint> {
    session_hosts::with_boot(|boot| {
        let boot = boot?;
        let mapped = boot.herdr_endpoint(channel)?;
        let configured = boot.config().herdr.endpoints.get(&mapped.key)?;
        (configured.mode == EndpointMode::UserDefault).then(|| HerdrLaunchEndpoint {
            execution_node: mapped.execution_node.clone(),
            config_key: mapped.key.clone(),
            socket_addr: mapped.socket_path.to_string_lossy().into_owned(),
            herdr_session: mapped.herdr_session.clone(),
        })
    })
}
