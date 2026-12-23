use super::*;

#[tokio::test]
async fn slash_and_text_clear_refuse_foreign_owner_before_discard_pg() {
    let rig = Rig::start().await;
    for (n, entry) in [(101, Entry::Slash), (102, Entry::Text)] {
        let (channel, _) = rig.channel(n, Fault::Clean).await;
        sqlx::query("INSERT INTO intake_session_owners (provider, raw_channel_id, owner_instance_id, generation) VALUES ($1, $2, 'clear-remote-owner', 0)")
            .bind(rig.data.provider.as_str()).bind(channel.to_string()).execute(&rig.pool).await.unwrap();
        let mailbox = rig.shared().mailbox(channel);
        let before = mailbox.snapshot().await;
        let replies = rig.clear(entry, channel).await;
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains("clear-remote-owner"), "{replies:?}");
        assert!(
            !replies[0].contains(SESSION_CLEARED_RESPONSE),
            "{replies:?}"
        );
        let after = mailbox.snapshot().await;
        assert_eq!(
            after.intervention_queue.len(),
            before.intervention_queue.len()
        );
        assert_eq!(after.pending_user_dispatch, before.pending_user_dispatch);
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
        assert!(rig.shared().catch_up_retry_pending.contains_key(&channel));
        let core = rig.shared().core.lock().await;
        assert_eq!(core.sessions[&channel].session_id.as_deref(), Some("sid"));
        assert!(!core.sessions[&channel].cleared);
    }
    rig.finish().await;
}

async fn invoke_text_stop(rig: &Rig, channel: ChannelId) {
    let mut message = serenity::Message::default();
    message.id = MessageId::new(channel.get() + 3);
    message.channel_id = channel;
    message.author.id = UserId::new(OWNER);
    message.author.name = "stop-entry".into();
    message.content = "!stop".into();
    assert!(
        crate::services::discord::commands::handle_text_command(
            &rig.ctx, &message, &rig.data, channel, "!stop"
        )
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn text_stop_without_local_turn_reaches_remote_owner_lookup_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(1_479_671_304_259_004_001);
    sqlx::query("INSERT INTO sessions (session_key, provider, status, channel_id, instance_id, last_heartbeat) VALUES ('remote-stop-fixture', $1, 'turn_active', $2, 'unavailable-stop-owner', NOW())")
        .bind(rig.data.provider.as_str()).bind(channel.to_string()).execute(&rig.pool).await.unwrap();
    invoke_text_stop(&rig, channel).await;
    let calls = rig.api.take();
    assert!(
        calls
            .iter()
            .any(|call| call.contains("owner에 전달하지 못했어요")),
        "{calls:?}"
    );
    rig.finish().await;
}

#[tokio::test]
async fn text_stop_cancels_local_turn_when_pg_is_unavailable_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(1_479_671_304_259_004_002);
    let token = Arc::new(CancelToken::new());
    assert!(
        rig.shared()
            .mailbox(channel)
            .try_start_turn(
                token.clone(),
                UserId::new(OWNER),
                MessageId::new(channel.get() + 1),
            )
            .await
    );
    rig.pool.close().await;
    invoke_text_stop(&rig, channel).await;
    assert!(token.cancelled.load(Ordering::SeqCst));
    rig.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn text_stop_remote_owner_answers_once_through_forwarding_pg() {
    let rig = Rig::start().await;
    let channel = ChannelId::new(1_479_671_304_259_004_003);
    let holder = "remote-text-stop-holder";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let origin = format!("http://{address}");
    let _seam =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = crate::config::Config::default();
    config.cluster.nodes.insert(
        holder.into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin.clone()),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
        },
    );
    crate::config_live_reload::install(config);
    sqlx::query("INSERT INTO worker_nodes (instance_id, status, capabilities, last_heartbeat_at) VALUES ($1, 'online', $2, NOW())")
        .bind(holder).bind(serde_json::json!({"agentdesk_api":{"base_url": origin,"cancel_forwarding_v1":true}}))
        .execute(&rig.pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (session_key, provider, status, channel_id, instance_id, last_heartbeat) VALUES ('remote-stop-success-fixture', $1, 'turn_active', $2, $3, NOW())")
        .bind(rig.data.provider.as_str()).bind(channel.to_string()).bind(holder).execute(&rig.pool).await.unwrap();

    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    assert_ne!(local, holder);
    let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = received.clone();
    let peer = axum::Router::new().route(
        "/api/turns/{target}/cancel",
        axum::routing::post(
            move |axum::extract::Path(target): axum::extract::Path<String>,
                  headers: axum::http::HeaderMap,
                  axum::Json(body): axum::Json<Value>| {
                let seen = seen.clone();
                let local = local.clone();
                async move {
                    assert_eq!(target, channel.to_string());
                    assert_eq!(
                        headers["x-agentdesk-session-owner"].to_str().unwrap(),
                        holder
                    );
                    assert_eq!(headers["x-agentdesk-forwarded-by"].to_str().unwrap(), local);
                    assert_eq!(body, serde_json::json!({"force": false}));
                    seen.fetch_add(1, Ordering::SeqCst);
                    axum::Json(
                        serde_json::json!({"ok": true, "outcome": "herdr", "delivery": "sent"}),
                    )
                }
            },
        ),
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    invoke_text_stop(&rig, channel).await;
    let calls = rig.api.take();
    let replies: Vec<_> = calls
        .iter()
        .filter(|call| call.starts_with("POST ") && call.contains("/messages "))
        .collect();
    assert_eq!(replies.len(), 1, "{calls:?}");
    assert!(
        replies[0].contains("holder 노드가 중지 키를 보냈어요"),
        "{calls:?}"
    );
    assert_eq!(received.load(Ordering::SeqCst), 1);
    server.abort();
    drop(_live);
    rig.finish().await;
}

#[tokio::test(flavor = "current_thread")]
async fn host_policy_clear_refuses_foreign_canonical_execution_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedState,
        test_support::{owner, record},
    };
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    let rig = Rig::start_with_api(Recorder::start().await, ProviderKind::Claude).await;
    let (channel, _) = rig.channel(103, Fault::Clean).await;
    let key = rig.key(channel).await;
    let mut owner = owner(&channel.to_string());
    owner.discord_token_hash = rig.shared().token_hash.clone();
    owner.logical_key = key.rsplit_once(':').unwrap().1.into();
    owner.owner_node = "held-foreign-owner".into();
    let mut execution = record(&owner, "held-foreign-execution", HostedState::Bound);
    execution.location.as_mut().unwrap().execution_node = owner.owner_node.clone();
    sqlx::query("UPDATE sessions SET identity_kind='discord_channel', discord_token_hash=$2, channel_id=$3, hosted_execution=$4 WHERE session_key=$1")
        .bind(&key).bind(&owner.discord_token_hash).bind(channel.to_string())
        .bind(serde_json::to_value(execution).unwrap()).execute(&rig.pool).await.unwrap();
    let mailbox = rig.shared().mailbox(channel);
    let before = mailbox.snapshot().await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    for (relation, direct_herdr) in [
        (Relation::Unresolved, false),
        (Relation::NotChild, false),
        (Relation::NotChild, true),
    ] {
        let configured = direct_herdr
            .then_some((channel.get(), local.as_str()))
            .into_iter()
            .collect::<Vec<_>>();
        let _hosts = crate::config::session_hosts::force_for_test(Some(&local), &configured);
        let _relation = force_relation_for_test(channel.get(), relation);
        let replies = rig.clear(Entry::Text, channel).await;
        assert_eq!(replies.len(), 1);
        assert!(
            replies[0].contains("held-foreign-owner"),
            "{relation:?}/{direct_herdr}: {replies:?}"
        );
        assert_eq!(
            mailbox.snapshot().await.intervention_queue.len(),
            before.intervention_queue.len()
        );
        assert_eq!(rig.stored_selector(channel).await.as_deref(), Some("sid"));
    }
    rig.finish().await;
}

#[tokio::test]
async fn clear_does_not_discard_on_durable_owner_query_failure_pg() {
    let rig = Rig::start().await;
    let (channel, _) = rig.channel(104, Fault::Clean).await;
    let mailbox = rig.shared().mailbox(channel);
    let before = mailbox.snapshot().await;
    rig.pool.close().await;
    let replies = rig.clear(Entry::Slash, channel).await;
    assert_eq!(replies.len(), 1);
    assert!(
        replies[0].contains("소유 노드를 확인하지 못했어요"),
        "{replies:?}"
    );
    assert_eq!(
        mailbox.snapshot().await.intervention_queue.len(),
        before.intervention_queue.len()
    );
    assert_eq!(
        rig.shared().core.lock().await.sessions[&channel]
            .session_id
            .as_deref(),
        Some("sid")
    );
    rig.finish().await;
}
