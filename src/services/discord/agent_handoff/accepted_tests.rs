use super::*;

#[test]
fn headless_status_and_turn_identity_pass_through_the_handoff_response() {
    for (outcome, status) in [
        (
            HeadlessTurnStartOutcome::accepted("discord:111:222".into()),
            "accepted",
        ),
        (
            HeadlessTurnStartOutcome::started("discord:111:222".into(), None),
            "started",
        ),
        (
            HeadlessTurnStartOutcome::consumed("discord:111:222".into()),
            "consumed",
        ),
    ] {
        let target = AgentHandoffTurnTarget {
            to_agent_id: "adk-dashboard".into(),
            channel_id: "111".into(),
            channel_id_num: 111,
            channel_kind: AgentHandoffChannelKind::Cc,
            provider: ProviderKind::Claude,
            content: "envelope".into(),
        };
        let response = map_turn_start_result(&target, Ok(outcome)).unwrap();
        assert_eq!(response.channel_id_num, 111);
        let response = response.to_value();
        assert_eq!(
            response,
            serde_json::json!({
                "ok": true,
                "to_agent_id": "adk-dashboard",
                "channel_id": "111",
                "channel_kind": "cc",
                "turn_id": "discord:111:222",
                "status": status,
            })
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn thread_worker_dispatch_and_recursion_guard_pg() {
    use super::ThreadWorkerHandoff;
    use crate::services::agents::delegation::thread_worker::refuse_worker_delegation;
    use crate::services::agents::delegation::{HandoffOrigin, handoff_origin};
    use crate::services::discord::admin_host_guard::tests::api_child;
    use crate::services::discord::health::test_support::{HeadlessHost, admit_child_thread};
    use poise::serenity_prelude::ChannelId;
    use std::sync::{Arc, atomic::Ordering};

    if !api_child(concat!(
        module_path!(),
        "::thread_worker_dispatch_and_recursion_guard_pg"
    )) {
        return;
    }
    const AGENT: &str = "thread-start-agent";
    let parent = ChannelId::new(7_336_001);
    let thread = ChannelId::new(7_336_002);
    let host = HeadlessHost::with_thread(parent, thread, ProviderKind::Claude).await;
    let hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(parent.get(), "test-node")],
    );
    let kind = crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    let tui = admit_child_thread(parent, thread, kind);
    let bound = parent.to_string();
    crate::db::agents::insert_agent_channels_for_tests(&host.pool, AGENT, Some(&bound), None).await;
    let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
        Arc::new(host.pool.clone()),
        Some(host.registry.clone()),
    ));
    let delegate = async || {
        let HandoffOrigin {
            metadata,
            delegation,
            route,
            ..
        } = handoff_origin(&host.pool, AGENT, AGENT, true, Some("G-1"), None, None)
            .await
            .unwrap();
        let handoff = ThreadWorkerHandoff {
            agent_id: AGENT,
            prompt: "조사해 줘",
            prefix: true,
            expect_reply: None,
            source: None,
            metadata,
            terms: DelegationTerms::from_request(true, AGENT, None, None, None).unwrap(),
            delegation: &delegation.unwrap(),
            parent: parent.get(),
        };
        Box::pin(handoff.start(&host.registry, &host.pool, route))
            .await
            .unwrap()
    };

    HeadlessHost::count_dispatches(thread);
    let capture = host.capture_turn(thread, "worker");
    let first = delegate().await;
    assert_eq!(first.channel_id_num, thread.get());
    assert_eq!((first.channel_kind, first.status), ("thread", "started"));
    let (submitted, _) = capture.await;
    assert!(submitted.contains("조사해 줘"), "{submitted}");
    let retried = delegate().await;
    assert_eq!(retried.turn_id, first.turn_id);
    assert_eq!(HeadlessHost::dispatches(thread), 1);
    assert_eq!(host.mock.opened_threads.load(Ordering::SeqCst), 1);

    let recorded: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_logs WHERE entity_type = 'delegation_target'")
            .fetch_all(&host.pool)
            .await
            .unwrap();
    assert_eq!(recorded, [format!("channel={thread}")]);
    let refused = refuse_worker_delegation(&host.pool, AGENT, Some(thread.get()), None).await;
    assert_eq!(refused, Err((403, "delegation_worker_cannot_delegate")));
    outbox.abort();
    drop((tui, hosts));
    host.close().await;
}
