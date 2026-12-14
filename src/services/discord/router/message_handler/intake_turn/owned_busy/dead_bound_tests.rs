//! Recovery compares the recorded owner with the provider asking to recover the turn.
use adk_runtime::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLocation, HostedObservation, HostedOwner, HostedState, SourceRef,
};
use adk_runtime::services::{
    herdr_launch::HerdrLaunchEndpoint, provider::ProviderKind, turn_host::HerdrTurnPlan,
};
use agentdesk::router_test_support::owner_differs_for_test as owner_differs;

const NODE: &str = "mac-mini";
const SOCKET: &str = "/tmp/i8422-herdr.sock";

fn plan_and_record(provider: &str, channel: u64) -> (HerdrTurnPlan, HostedExecution) {
    let owner = HostedOwner {
        provider: provider.into(),
        discord_token_hash: "fixture".into(),
        channel_id: channel.to_string(),
        logical_key: "AgentDesk-dead-bound".into(),
        owner_node: NODE.into(),
        runtime_root: "/adk/runtime".into(),
    };
    let nonce = "0123456789abcdef0123456789abcdef";
    let record = HostedExecution {
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: "mini".into(),
            socket_addr: SOCKET.into(),
            named_session: "agentdesk".into(),
            pane_id: "w1-1".into(),
        }),
        expected: None,
        source_ref: SourceRef {
            runtime_root: owner.runtime_root.clone(),
            channel: owner.channel_id.clone(),
            provider: owner.provider.clone(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
        owner,
    };
    let plan = HerdrTurnPlan {
        endpoint: HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: "mini".into(),
            socket_addr: SOCKET.into(),
            herdr_session: "agentdesk".into(),
        },
        row: Some(HostedObservation::known_fixture(record.clone())),
        bootstrap: false,
    };
    (plan, record)
}

#[test]
fn the_owner_is_compared_with_the_asking_provider_never_a_claude_constant() {
    let channel = 8_422_001;
    let root = std::path::Path::new("/adk/runtime");
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let (plan, record) = plan_and_record(provider.as_str(), channel);
        let at = record.location.clone().unwrap();
        let ids = (&provider, "fixture", channel, "AgentDesk-dead-bound");
        assert!(
            !owner_differs((&record, &at), &plan, ids, (root, NODE)),
            "{provider:?}: its own execution is recoverable"
        );
        let other = match provider {
            ProviderKind::Claude => ProviderKind::Codex,
            _ => ProviderKind::Claude,
        };
        let ids = (&other, "fixture", channel, "AgentDesk-dead-bound");
        assert!(
            owner_differs((&record, &at), &plan, ids, (root, NODE)),
            "{provider:?}: another provider's execution is never this one's"
        );
        let mut retired = record.clone();
        retired.state = HostedState::Retired;
        let ids = (&provider, "fixture", channel, "AgentDesk-dead-bound");
        assert!(owner_differs((&retired, &at), &plan, ids, (root, NODE)));
        let ids = (&provider, "other-token", channel, "AgentDesk-dead-bound");
        assert!(owner_differs((&record, &at), &plan, ids, (root, NODE)));
    }
}
