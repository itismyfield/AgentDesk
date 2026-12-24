//! The boot-configured user_default endpoint of a channel.

use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host::thread_host::{
    PolicyHost, current_execution_cached, parent_policy,
};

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
    Some(crate::services::turn_host::launch_endpoint(endpoint))
}
