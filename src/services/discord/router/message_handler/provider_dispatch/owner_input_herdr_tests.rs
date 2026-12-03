//! The owner's launch hook at each Herdr and Codex create driver's hand-over point: a real Herdr
//! socket rig or tmux server, the owner's V2 actor, and what reached the pane.
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
};
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::herdr_admission::{Admission, force_for_test};
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use scope::Lineage;
use serde_json::{Value, json};
use std::sync::Arc;

#[path = "owner_input_herdr_busy_operation_tests.rs"]
mod busy_operation;
pub(in super::super) use busy_operation::{ObservedRegistration, live_source};

impl HerdrOwner {
    pub(in super::super) fn start(provider: &str, channel: u64) -> Self {
        Self::start_with(provider, channel, PROMPT)
    }

    /// The recorded execution of the rig's pane, `state` as the turn host read it.
    pub(in super::super) fn record(&self, provider: &str, state: HostedState) -> HostedExecution {
        let owner = HostedOwner {
            provider: provider.into(),
            discord_token_hash: "owned-herdr".into(),
            channel_id: self.channel.to_string(),
            logical_key: self.logical.clone(),
            owner_node: NODE.into(),
            runtime_root: "/adk/runtime".into(),
        };
        HostedExecution {
            schema: 1,
            state,
            execution_nonce: self.execution.clone(),
            location: Some(HostedLocation {
                host: "herdr".into(),
                execution_node: NODE.into(),
                endpoint_config_key: KEY.into(),
                socket_addr: self.rig.socket().display().to_string(),
                named_session: SESSION.into(),
                pane_id: PANE.into(),
            }),
            expected: Some(self.rig.expected(&self.execution)),
            source_ref: SourceRef {
                runtime_root: owner.runtime_root.clone(),
                channel: owner.channel_id.clone(),
                provider: provider.into(),
                logical_key: self.logical.clone(),
                execution_nonce: self.execution.clone(),
                initial_source: None,
                baseline_event_seq: None,
            },
            owner,
        }
    }

    pub(in super::super) fn endpoint(&self) -> HerdrLaunchEndpoint {
        HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: self.rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        }
    }
}

