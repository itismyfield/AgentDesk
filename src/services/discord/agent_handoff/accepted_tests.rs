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
    use super::thread_worker::{ThreadWorkerHandoff, start_thread_worker};
    use crate::services::agents::delegation::thread_worker::refuse_worker_delegation;
    use crate::services::agents::delegation::{HandoffOrigin, handoff_origin};
    use crate::services::discord;
    use crate::services::discord::test_fixtures::discord_http::MockDiscord;
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;

    const PARENT: u64 = 7_336_000_001;
    const THREAD: u64 = 7_336_000_002;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("test-node"), &[(PARENT, "test-node")]);
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let parent = PARENT.to_string();
    crate::db::agents::insert_agent_channels_for_tests(&pool, "sec", Some(&parent), None).await;
    let mock = MockDiscord::start_with(std::sync::Arc::new(|_, path| {
        let thread = json!({"id": THREAD.to_string(), "type": 11, "guild_id": "42",
            "name": "worker", "parent_id": PARENT.to_string()});
        let channel = json!({"id": PARENT.to_string(), "type": 0, "guild_id": "42",
            "name": "secretary"});
        match path {
            path if path.ends_with(&format!("/channels/{PARENT}/threads")) => Some((201, thread)),
            path if path.ends_with(&format!("/channels/{THREAD}")) => Some((200, thread)),
            path if path.ends_with(&format!("/channels/{PARENT}")) => Some((200, channel)),
            _ => None,
        }
    }))
    .await;
    let (_, gateway, gateway_server) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared.settings.write().await.allowed_channel_ids = vec![PARENT];
    let ctx = discord::gateway_context_for_test(mock.http.clone(), gateway).await;
    discord::ready_gateway_for_test(&shared, ctx);
    let registry = HealthRegistry::new();
    registry.register("claude".into(), shared).await;

    for _ in 0..2 {
        let HandoffOrigin {
            metadata,
            delegation,
            route,
            ..
        } = handoff_origin(&pool, "sec", "sec", true, Some("G-1"), None, None)
            .await
            .unwrap();
        let handoff = ThreadWorkerHandoff {
            agent_id: "sec",
            prompt: "조사해 줘",
            prefix: true,
            expect_reply: None,
            source: None,
            metadata,
            terms: DelegationTerms::from_request(true, "sec", None, None, None).unwrap(),
            delegation: &delegation.unwrap(),
            parent: PARENT,
        };
        if let Err(error) = start_thread_worker(&registry, &pool, handoff, route).await {
            assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE, "{error:?}");
        }
    }

    let opened = mock.calls_for(PARENT);
    let opened = opened.iter().filter(|call| call.ends_with("/threads"));
    assert_eq!(opened.count(), 1);
    let recorded: Vec<String> =
        sqlx::query_scalar("SELECT action FROM audit_logs WHERE entity_type = 'delegation_target'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(recorded, [format!("channel={THREAD}")]);
    let refused = refuse_worker_delegation(&pool, "sec", Some(THREAD), None).await;
    assert_eq!(refused, Err((403, "delegation_worker_cannot_delegate")));
    gateway_server.abort();
    pool.close().await;
    db.drop().await;
}
