//! Fixtures for restart-reader tests against an in-process Herdr server.

use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedLookup, HostedOwner, HostedRecord, HostedState,
    SourceRef,
};
use crate::services::discord::recovery_engine::herdr_reader::{
    Reconnect, reconnect_unless_pending,
};
use crate::services::session_host::herdr_socket_rig_tests::{
    HerdrRig, KEY, NODE, PANE, SESSION, SHELL,
};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

#[path = "herdr_reader_missing_tests.rs"]
mod missing;

fn record(rig: &HerdrRig) -> HostedExecution {
    let owner = HostedOwner {
        provider: "claude".into(),
        discord_token_hash: "hash".into(),
        channel_id: "1".into(),
        logical_key: "AgentDesk-claude-p9c-reader".into(),
        owner_node: NODE.into(),
        runtime_root: "/adk/runtime".into(),
    };
    HostedExecution {
        ownership: Default::default(),
        launch: None,
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: NONCE.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(rig.expected(NONCE)),
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: "claude".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: NONCE.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    }
}
