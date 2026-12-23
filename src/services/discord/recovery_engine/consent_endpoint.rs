//! The boot-configured user_default endpoint of a channel.

use crate::config::session_hosts::herdr_endpoint;
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host::thread_host::{
    PolicyHost, current_execution_cached, parent_policy,
};

/// `None` too for a channel on a session core, whose sessions need no Herdr server recovery.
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
    let herdr = herdr_endpoint(via_parent.unwrap_or(destination))?;
    (herdr.host == endpoint.host).then(|| crate::services::turn_host::launch_endpoint(endpoint))
}
