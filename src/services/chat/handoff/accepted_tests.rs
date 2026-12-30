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
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::server::routes::{AppState, agents::agent_handoff};
    use crate::services::chat::admin_host_guard::tests::api_child;
    use crate::services::chat::status::test_support::{HeadlessHost, admit_child_thread};
    use crate::services::chat::{
        input_mailbox_for_test, mailbox_finish_turn, mailbox_try_start_turn, runtime_store,
    };
    use crate::services::provider::CancelToken;
    use axum::Json;
    use axum::extract::{Path, State};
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
    host.hold_owner_wakes();
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    let hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(parent.get(), "test-node")],
    );
    let kind = crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    let tui = admit_child_thread(parent, thread, kind);
    let bound = parent.to_string();
    crate::db::agents::insert_agent_channels_for_tests(&host.pool, AGENT, Some(&bound), None).await;
    crate::db::agents::insert_agent_channels_for_tests(&host.pool, "expert", None, None).await;
    let outbox = tokio::spawn(crate::server::outbox_worker::message_outbox_loop(
        Arc::new(host.pool.clone()),
        Some(host.registry.clone()),
    ));
    let requester = 7_336_003_u64;
    host.mock.add_thread_kind(requester, parent.get(), 12);
    host.mock.add_thread_kind(thread.get(), parent.get(), 12);
    let due = chrono::Utc::now() + chrono::Duration::minutes(10);
    let secret = ["ghp", "0123456789abcdefABCDEF0123456789abcd"].join("_");
    let first_line = format!("환불 {secret} 내역 {}", "가".repeat(60));
    let prompt = format!("{first_line}\n시험 표식");
    let send = async |to: &str,
                      origin: &str,
                      channel: Option<u64>,
                      check: Option<bool>,
                      token: Option<&str>| {
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: Some(host.pool.clone()),
            config: Arc::new(crate::config::Config::default()),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: Some(host.registry.clone()),
            cluster_instance_id: None,
        };
        let body = serde_json::from_value(serde_json::json!({
            "from_agent_id":AGENT, "prompt":prompt, "delegation":true,
            "origin_id":origin, "requester_channel_id":channel.map(|id| id.to_string()),
            "message_kind":"user_decision", "expect_reply":token.map(|_| false),
            "next_check_at":check.map(|_| due.to_rfc3339())
        }))
        .unwrap();
        let mut headers = axum::http::HeaderMap::new();
        if let Some(token) = token {
            headers.insert("x-agentdesk-voice-token", token.parse().unwrap());
        }
        let handoff = Box::pin(agent_handoff(
            State(state),
            Path(to.into()),
            headers,
            Json(body),
        ));
        let (status, Json(value)) = handoff.await;
        (status.as_u16(), value)
    };

    let delegate = |to, origin, channel, check| send(to, origin, channel, check, None);
    let without_worker = delegate("expert", "G-0", Some(parent.get()), None).await;
    host.mock.close_thread(thread.get(), false);
    let (status, unstarted) = delegate(AGENT, "G-1", Some(requester), Some(true)).await;
    assert_eq!(status, 503, "{unstarted}");
    host.mock.add_thread_kind(thread.get(), parent.get(), 12);

    let busy = async |channel: ChannelId, message: u64| {
        let token = Arc::new(CancelToken::new());
        let (user, message) = (UserId::new(1), MessageId::new(message));
        mailbox_try_start_turn(&host.shared, channel, token, user, message).await
    };
    assert!(busy(thread, 7_336_101).await);

    host.mock.hold_accept.store(true, Ordering::SeqCst);
    let ((status, first), (retry_status, retry), ()) = {
        let first = delegate(AGENT, "G-1", Some(requester), Some(true));
        tokio::pin!(first);
        tokio::select! {
            result = &mut first => panic!("missing accept card: {result:?}"),
            _ = host.mock.accept_started.notified() => {}
        }
        let retry = delegate(AGENT, "G-1", None, None);
        let release = async {
            host.mock.release_accept.notify_one();
        };
        tokio::join!(biased; first, retry, release)
    };
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["channel_id"], thread.to_string());
    assert_eq!(first["status"], "accepted");
    assert_eq!(retry_status, 200, "{retry}");
    use sha2::{Digest, Sha256};
    let token = "a".repeat(64);
    let digest = hex::encode(Sha256::digest(&token));
    let scope = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "VOICE_HANDOFF_TOKEN_SHA256",
        digest.as_ref(),
    );
    let (status, refused) = delegate(AGENT, "G-2", Some(parent.get()), None).await;
    assert_eq!(status, 403, "{refused}");
    assert_eq!(refused["error"], "delegation_worker_cannot_delegate");
    assert!(busy(parent, 7_336_100).await);
    let beside_worker = delegate("expert", "G-3", Some(parent.get()), None).await;
    mailbox_finish_turn(&host.shared, &ProviderKind::Claude, parent).await;
    let state = input_mailbox_for_test(&host.shared, thread.get())
        .v2_request(|owner| owner.as_ref().unwrap().json())
        .await
        .unwrap();
    let items = state["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{state}");
    let submitted = items[0]["text"].as_str().unwrap();
    assert_eq!(retry["turn_id"], first["turn_id"]);
    assert!(first["accept_card"]["message_id"].is_string(), "{first}");
    assert_eq!(retry["accept_card"], first["accept_card"]);
    assert_eq!(host.mock.opened_threads.load(Ordering::SeqCst), 1);
    let created = host.mock.thread_creates.lock().unwrap()[0].clone();
    assert_eq!(created["type"], 12);
    let title = format!("위임 · 환불 *** 내역 {}", "가".repeat(30));
    assert_eq!(created["name"], title);
    let header = format!("↪ {AGENT} → {AGENT} · 사용자 결정");
    assert_eq!(submitted.matches(header.as_str()).count(), 1);
    assert!(
        submitted.contains(&format!("{header}\n\n> {first_line}\n> 시험 표식")),
        "{submitted}"
    );
    assert!(!submitted.contains("회신 필수"), "{submitted}");
    assert!(!submitted.contains(&format!("--to {AGENT}")), "{submitted}");
    {
        let posts = host.mock.channel_posts.lock().unwrap();
        let mut cards = posts
            .iter()
            .filter(|(channel, text)| *channel == requester && text.contains("**접수**"));
        let (_, card) = cards.next().unwrap();
        assert!(card.contains(&format!("<#{requester}> → <#{}>", thread.get())));
        assert!(!card.contains("G-1") && !card.contains(&secret));
        assert!(cards.next().is_none());
    }
    let kept: Option<i64> = sqlx::query_scalar(
        "SELECT (detail->>'next_check_at_ms')::BIGINT FROM audit_logs
          WHERE entity_type = 'delegation_target'",
    )
    .fetch_one(&host.pool)
    .await
    .unwrap();
    let voice =
        |to, id, channel: ChannelId, key| send(to, id, Some(channel.get()), None, Some(key));
    assert_eq!(voice(AGENT, "V-1", parent, &digest).await.0, 403);
    assert_eq!(voice("expert", "V-2", thread, &token).await.0, 403);
    assert_eq!(voice("expert", "V-3", parent, &token).await, without_worker);
    let (status, accepted) = voice(AGENT, "V-4", parent, &token).await;
    assert_eq!(status, 200, "{accepted}");
    assert_eq!(accepted["origin_id"], "V-4");
    mailbox_finish_turn(&host.shared, &ProviderKind::Claude, thread).await;
    let (_, ended_worker) = delegate("expert", "G-4", Some(thread.get()), None).await;
    assert_eq!(
        (beside_worker, &ended_worker["error"], kept),
        (
            without_worker,
            &serde_json::json!("delegation_worker_cannot_delegate"),
            Some(due.timestamp_millis())
        )
    );
    outbox.abort();
    drop((scope, tui, hosts));
    host.close().await;
}
