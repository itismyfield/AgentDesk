use super::*;
use crate::db::dispatched_sessions::hosted_execution::{
    HostedLocation, HostedObservation, HostedOwner, SourceRef,
};
use crate::services::hosted_launch::HostedLaunchEndpoint;
use crate::services::turn_host::HostedTurnPlan;

const NODE: &str = "mac-mini";
const SOCKET: &str = "/tmp/i8422-hosted.sock";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_screen_without_a_saved_choice_never_refuses_the_waiting_input_pg() {
    use crate::domain::ids::{MessageId, UserId};
    use crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage;
    use crate::services::chat::input::busy_send::payload_tests::{AcpSink, deliver_fresh_prompt};
    use crate::services::chat::{
        agy_delivery::projection::AgyProjection,
        input::start::test_support::replay_start::OwnedEnd,
        queue::{input_owner::ingress, mailbox_try_start_turn_behind_queue},
    };
    use crate::services::session_host::{
        HostKind, hosted_turn_launch::tests::Rig, surface_policy::uses_relay,
    };
    use crate::services::tui_o::{ownership, store::agy_delivery::TurnKey};
    use crate::services::turn_orchestrator::test_support::queue_item;
    for (channel, provider, kind) in [
        (13_069_101, ProviderKind::Codex, HostKind::Rex),
        (13_069_102, ProviderKind::Claude, HostKind::HerdrCore),
    ] {
        let rig = Rig::start(kind, provider.clone(), channel).await;
        let _writer = rig.ready_writer();
        rig.answers();
        assert_eq!(rig.turn(), Ok(()));
        crate::services::provider_hosting::install_provider_hosting_config(
            &crate::config::Config::default(),
        );
        let record = rig.record();
        let key = rig.session_key();
        let mut shared = make_shared_data_for_tests_with_storage(Some(rig.pool.clone()));
        let data = std::sync::Arc::get_mut(&mut shared).unwrap();
        data.provider = provider.clone();
        data.token_hash = record.owner.discord_token_hash.clone();
        let id = ChannelId::new(channel);
        let message = MessageId::new(100_000_000_000_000 + channel);
        let mailbox = shared.mailbox(id);
        mailbox
            .v2_ensure_channel(&shared.queue_persistence_context(&provider), id)
            .await
            .unwrap();
        let item = queue_item(channel, message.get(), 7, 5, "waiting input".to_string());
        mailbox
            .v2_admit_ticket(item, format!("fixture-{message}"))
            .await
            .unwrap();
        let host =
            crate::services::turn_host::for_turn(Some(&rig.pool), &provider, channel, Some(&key))
                .await;
        rig.core(kind).world().sessions[0].end(None);
        assert_eq!(rig.record().state, HostedState::Bound);
        assert!(!uses_relay(&provider, channel));
        let at = (&provider, id, record.owner.logical_key.as_str());
        let got = recover(
            &shared,
            at,
            &host,
            &shared.mailbox(id),
            LeaseRef::Acquire,
            || {},
        )
        .await;
        assert!(matches!(got, DeadBound::Retry(_)));
        assert_eq!(rig.record().state, HostedState::Retired);
        assert_eq!(ingress::execution(&provider, channel), Execution::Acp);
        let (owner, _result) = OwnerTurn::claimed_for_test(&shared, id).await;
        let front = owner.claim().front().clone();
        assert_eq!(front.1.message_id, message.get());
        let cancel = Arc::new(CancelToken::new());
        assert!(
            mailbox_try_start_turn_behind_queue(
                &shared,
                id,
                cancel.clone(),
                UserId::new(7),
                message,
                Some(front.clone())
            )
            .await
        );
        crate::services::chat::increment_global_active(&shared, "waiting input");
        owner.settle(OwnedEnd::HandOff).await;
        let root = crate::config::runtime_root().unwrap();
        crate::services::chat::finish::native_prepare::fixtures::activate(&shared, &root);
        crate::services::chat::agy_delivery::record_custody_scan(&root, [channel]);
        ownership::gate(provider.as_str()).acquired();
        let turn = TurnKey {
            destination: id.into(),
            id: message.into(),
            nonce: cancel.turn_nonce().unwrap().parse().unwrap(),
        };
        let wire = AcpSink::for_channel(channel);
        Box::pin(deliver_fresh_prompt(
            &root,
            turn,
            uuid::Uuid::new_v4(),
            &front.1.text,
            &wire,
            &AgyProjection(shared.clone()),
        ))
        .await;
        let received = std::fs::read_to_string(root.join("acp-received")).unwrap();
        assert_eq!(received.matches("waiting input").count(), 1);
        assert_eq!(
            wire.0
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.as_str() == "fresh answer")
                .count(),
            1
        );
        assert!(!mailbox.has_active_turn().await.unwrap());
    }
}

fn plan_and_record(provider: &str, channel: u64) -> (HostedTurnPlan, HostedExecution) {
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
        ownership: Default::default(),
        launch: None,
        direct: false,
        schema: 1,
        state: HostedState::Bound,
        execution_nonce: nonce.into(),
        location: Some(HostedLocation {
            host: "herdr_core".into(),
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
    let plan = HostedTurnPlan {
        host: crate::services::session_host::HostKind::HerdrCore,
        endpoint: HostedLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: "mini".into(),
            socket_addr: SOCKET.into(),
            session_name: "agentdesk".into(),
        },
        row: Some(HostedObservation::known_fixture(record.clone())),
        bootstrap: false,
    };
    (plan, record)
}

#[test]
fn the_owner_is_compared_with_the_asking_provider_never_a_claude_constant() {
    let channel = ChannelId::new(8_422_001);
    let root = std::path::Path::new("/adk/runtime");
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let (plan, record) = plan_and_record(provider.as_str(), channel.get());
        let ids = (&provider, "fixture", channel, "AgentDesk-dead-bound");
        assert!(
            !owner_differs(&record, &plan, ids, (root, NODE)),
            "{provider:?}: its own execution is recoverable"
        );
        let other = match provider {
            ProviderKind::Claude => ProviderKind::Codex,
            _ => ProviderKind::Claude,
        };
        let ids = (&other, "fixture", channel, "AgentDesk-dead-bound");
        assert!(
            owner_differs(&record, &plan, ids, (root, NODE)),
            "{provider:?}: another provider's execution is never this one's"
        );
        let mut retired = record.clone();
        retired.state = HostedState::Retired;
        let ids = (&provider, "fixture", channel, "AgentDesk-dead-bound");
        assert!(owner_differs(&retired, &plan, ids, (root, NODE)));
        let ids = (&provider, "other-token", channel, "AgentDesk-dead-bound");
        assert!(owner_differs(&record, &plan, ids, (root, NODE)));
    }
}
