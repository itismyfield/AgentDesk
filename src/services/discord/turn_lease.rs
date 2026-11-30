//! Operator inspect and release of one mailbox episode, resolved through the health registry.
//! The release itself and its lease types live in `turn_finalizer`'s `operator_release`.
use std::sync::Arc;

use serenity::model::id::ChannelId;

use super::SharedData;
pub(crate) use super::turn_finalizer::terminal_handler::operator_release::{
    LeaseError, LeaseIdentity, ReleaseRequest,
};
use super::turn_finalizer::terminal_handler::operator_release::{
    identity, matching_inflight, release_on,
};
use crate::services::provider::ProviderKind;

mod registry;
pub(crate) use registry::{inspect, release};

impl SharedData {
    /// Non-creating lookup for probes and operator recovery.
    pub(in crate::services::discord) fn mailbox_peek(
        &self,
        channel_id: ChannelId,
    ) -> Option<crate::services::turn_orchestrator::ChannelMailboxHandle> {
        self.mailboxes.peek(channel_id)
    }
}

#[cfg(test)]
#[path = "turn_lease_tests.rs"]
mod tests;
