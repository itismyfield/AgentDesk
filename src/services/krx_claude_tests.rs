//! Shared Claude Herdr first-input fixtures.

#[cfg(unix)]
pub(crate) mod claude_herdr_first_input {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedExecution, HostedLocation, HostedOwner, HostedState, SourceRef,
    };
    use crate::services::session_host::HerdrTarget;
    use crate::services::session_host::herdr_endpoints;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };

    pub(crate) const NONCE: &str = "00112233445566778899aabbccddee01";

    pub(crate) fn bound_target(
        rig: &HerdrRig,
        logical: &str,
        channel: u64,
    ) -> (HostedOwner, HerdrTarget) {
        let owner = HostedOwner {
            provider: "claude".into(),
            discord_token_hash: "hash".into(),
            channel_id: channel.to_string(),
            logical_key: logical.into(),
            owner_node: NODE.into(),
            runtime_root: "test".into(),
        };
        let record = HostedExecution {
            ownership: Default::default(),
            launch: None,
            schema: 1,
            state: HostedState::Bound,
            execution_nonce: NONCE.into(),
            owner: owner.clone(),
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
                runtime_root: "test".into(),
                channel: channel.to_string(),
                provider: "claude".into(),
                logical_key: logical.into(),
                execution_nonce: NONCE.into(),
                initial_source: None,
                baseline_event_seq: None,
            },
        };
        (owner, herdr_endpoints().target(&record).unwrap())
    }
}
