use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use poise::serenity_prelude::ChannelId;
use tower::ServiceExt;

use crate::services::discord::host_teardown_fixture_test_host::runtime;
use crate::services::discord::host_teardown_gate::test_support::{
    Stored, busy_turn, channel_key, seed, turn_kept,
};

async fn post_repair(
    registry: std::sync::Arc<crate::services::discord::health::HealthRegistry>,
    pool: &sqlx::PgPool,
    channel: ChannelId,
) -> (StatusCode, serde_json::Value) {
    let tx = crate::eventbus::new_broadcast();
    let buf = crate::eventbus::spawn_batch_flusher(tx.clone());
    let config = crate::config::Config::default();
    let app = crate::server::routes::api_router_with_pg(
        config,
        tx,
        buf,
        Some(registry),
        Some(pool.clone()),
    );
    let body = serde_json::json!({"channel_id": channel.get(), "provider": "claude"});
    let mut request = Request::builder()
        .method("POST")
        .uri("/doctor/stale-mailbox/repair")
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(axum::extract::ConnectInfo(
        "127.0.0.1:8791".parse::<std::net::SocketAddr>().unwrap(),
    ));
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).expect("json body"))
}

async fn session_status(pool: &sqlx::PgPool, key: &str) -> Option<String> {
    sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn stale_mailbox_repair_refuses_live_actor_without_execution_end_proof_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, registry) = runtime(&pool).await;
    for (n, stored) in Stored::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_299_585_000_000 + n as u64);
        let name = format!("AgentDesk-claude-p4a-repair-{n}");
        let key = channel_key(&shared, &name);
        seed(&pool, &key, &name, channel.get(), stored).await;
        sqlx::query(
            "UPDATE sessions SET thread_channel_id = $2, status = 'turn_active' WHERE session_key = $1",
        )
        .bind(&key)
        .bind(channel.get().to_string())
        .execute(&pool)
        .await
        .unwrap();
        let before = session_status(&pool, &key).await;
        let token = busy_turn(&shared, channel, &name).await;
        let (status, json) = post_repair(registry.clone(), &pool, channel).await;
        let case = format!("{stored:?} {json}");
        assert_eq!(status, StatusCode::CONFLICT, "{case}");
        assert_eq!(json["safety_gate"], "execution_unverified", "{case}");
        assert_eq!(json["applied"], false, "{case}");
        assert!(turn_kept(&shared, channel, &token).await, "{case}");
        assert_eq!(session_status(&pool, &key).await, before, "{case}");
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn stale_mailbox_repair_refuses_while_the_owner_queue_holds_input_pg() {
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::PendingQueueItem;
    use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_queue};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, registry) = runtime(&pool).await;
    let (mailboxes, token) = shared.queue_fixture_parts();
    let context = QueuePersistenceContext::new(&ProviderKind::Claude, token, None);
    let cases = [
        (1, None, false),
        (0, Some(b"[]".as_slice()), false),
        (0, Some(b"{".as_slice()), false),
        (0, None, false),
        (1, None, true),
        (0, Some(br#"{"version":2,"items":[{"author_id":7,"message_id":9761,"text":"unowned","queued_generation":1}],"retained_inputs":[],"head_injection":null,"terminal_identities":[]}"#.as_slice()), false),
    ];
    for (n, (v2_items, raw, attempted)) in cases.into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_299_835_000_000 + n as u64);
        let handle = mailboxes.handle(channel);
        let mut owner_file = None;
        if v2_items > 0 {
            let (path, namespace) = v2_queue(&context, channel).unwrap();
            handle.v2_adopt(path.clone(), namespace).await.unwrap();
            let item: PendingQueueItem = serde_json::from_value(serde_json::json!({
                "author_id": 7, "message_id": 9_761, "channel_id": channel.get(),
                "source_message_ids": [9_761], "queued_generation": 1, "text": "owner input"}))
            .unwrap();
            let attempt = serde_json::json!({"nonce": "gate", "provider": "claude",
                "target": {"host": "tmux", "owner": "gate", "root": "/test", "execution_nonce": "e"},
                "source": {"kind": "pre_source", "expected_session_id": null,
                    "expected_transcript": null, "binding_watermark": null}});
            let enqueued = handle.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("no owner")?;
                let queued = owner.enqueue_fixture(&item).map_err(|e| format!("{e:?}"))?;
                if attempted {
                    let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
                    let unit = |item: &PendingQueueItem| Some((String::new(), item.text.clone()));
                    let key = owner.reserve_unit(attempt, unit)?;
                    drop(owner.arm(&key, u64::MAX - 60_000)?);
                }
                Ok(queued)
            });
            assert_eq!(enqueued.await, Ok(true));
            owner_file = Some((std::fs::read(&path).unwrap(), path));
        }
        let stored_key = if let Some(raw) = raw {
            let (path, _) = v2_queue(&context, channel).unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, raw).unwrap();
            let disk = crate::services::turn_orchestrator::read_channel_queue(
                &ProviderKind::Claude,
                token,
                channel,
            );
            if raw.starts_with(br#"{"version":2"#) {
                assert!(disk.unwrap().unwrap().holds_input());
            } else {
                assert!(disk.is_err());
            }
            owner_file = Some((raw.to_vec(), path));
            let name = format!("AgentDesk-claude-raw-{n}");
            let key = channel_key(&shared, &name);
            seed(&pool, &key, &name, channel.get(), Stored::ALL[0]).await;
            sqlx::query("UPDATE sessions SET thread_channel_id = $2, status = 'turn_active' WHERE session_key = $1")
                .bind(&key).bind(channel.get().to_string()).execute(&pool).await.unwrap();
            Some(key)
        } else {
            None
        };
        let depth = handle.snapshot().await.queue_depth();
        let waiting = if attempted { 0 } else { v2_items };
        assert_eq!(
            depth, waiting,
            "a front an attempt carries is no longer waiting"
        );
        let (status, json) = post_repair(registry.clone(), &pool, channel).await;
        let case = format!(
            "v2={v2_items} raw={} attempted={attempted} {json}",
            raw.is_some()
        );
        if v2_items == 0 && raw.is_none() {
            assert_eq!(status, StatusCode::OK, "{case}");
            continue;
        }
        assert_eq!(status, StatusCode::CONFLICT, "{case}");
        assert_eq!(json["safety_gate"], "queue_not_empty", "{case}");
        assert_eq!(json["applied"], false, "{case}");
        if let Some(key) = stored_key {
            assert_eq!(
                session_status(&pool, &key).await.as_deref(),
                Some("turn_active"),
                "{case}"
            );
        }
        assert_eq!(
            json["post_repair_mailbox"]["queue_depth"], waiting,
            "{case}"
        );
        assert_eq!(json["post_repair_mailbox"]["holds_input"], true, "{case}");
        assert_eq!(handle.snapshot().await.queue_depth(), depth, "{case}");
        if let Some((bytes, path)) = owner_file {
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{case}");
        }
    }
    pool.close().await;
    db.drop().await;
}
