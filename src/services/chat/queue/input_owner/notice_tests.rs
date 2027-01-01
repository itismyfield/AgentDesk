use super::super::drive::{Drive, claim_turn, wake};
use super::super::effect::{Completion, Leaf, PreparedPayload};
use super::super::pump::submit_front;
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
use std::sync::{Arc, Mutex};

const CHANNEL: u64 = 7_272_601;
const BASE: u64 = 1_490_000_000_000_007_000;

fn item(n: u64, sources: &[u64], reply: Option<&str>) -> PendingQueueItem {
    let ids: Vec<u64> = sources.iter().map(|s| BASE + s).collect();
    serde_json::from_value(json!({"author_id":7,"message_id":BASE + n,"channel_id":CHANNEL,
        "source_message_ids":ids,"queued_generation":5,"text":format!("input {n}"),"reply_context":reply}))
    .unwrap()
}

async fn admit(handle: &ChannelMailboxHandle, original: PendingQueueItem, ticket: &str) {
    handle
        .v2_admit_ticket(original, ticket.into())
        .await
        .unwrap();
}

async fn attempt(handle: &ChannelMailboxHandle, nonce: &str, submitted: Option<bool>) {
    let attempt = json!({"nonce":nonce,"provider":"claude",
        "target":{"host":"tmux","owner":format!("notice-{nonce}"),"root":"/test","execution_nonce":"e"},
        "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
    handle
        .v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let key =
                owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone())))?;
            drop(owner.arm(&key, 1)?);
            match submitted {
                Some(true) => owner.settle(&key, true, 2),
                Some(false) => owner.tick(40_000),
                None => Ok(()),
            }
        })
        .await
        .unwrap();
}

async fn posts(pool: &sqlx::PgPool) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT content, COALESCE(reason_code, ''), source FROM message_outbox WHERE target = $1 ORDER BY id")
        .bind(format!("channel:{CHANNEL}"))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn exhaust_setup(handle: &ChannelMailboxHandle) {
    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            for now in [0, 30_000, 90_000, 210_000] {
                owner.tick(now)?;
                let front = owner.front().ok_or("missing held input")?;
                if owner.grant_front(&front)? {
                    owner
                        .claim_turn(front.1.message_id, &front)
                        .ok_or("not claimed")?;
                    owner.retry_setup_claimed((&front, owner.claim_number()), now, None)?;
                }
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_setup_notice_is_owed_removal_once_its_input_starts_a_turn_pg() {
    use crate::db::message_outbox::{claim_pending, holds_lease, routine_incident::Lease, settle};
    use crate::services::chat::agy_delivery::recovery_tests::agy_screen_asks_permission_first;
    use sqlx::Row;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let file = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join("setup")
        .join(format!("{CHANNEL}.json"));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle.v2_adopt(file.clone(), "setup".into()).await.unwrap();
    admit(&handle, item(1, &[1], None), "held").await;
    exhaust_setup(&handle).await;
    assert_eq!(drain(&pool, &handle, "claude", CHANNEL, None).await, Ok(1));
    let claim = || claim_pending(&pool, "test-relay", 60, ("fixture", 60));
    let rows = claim().await.unwrap();
    assert_eq!(rows.len(), 1);
    let id: i64 = rows[0].get("id");
    let posting = Lease {
        id,
        claim_owner: "test-relay",
        claimed_at: rows[0].get("claimed_at"),
    };
    assert!(holds_lease(&pool, posting).await.unwrap());
    assert!(settle(&pool, posting, "sent", None, 0, None).await.unwrap());
    drain(&pool, &handle, "claude", CHANNEL, None)
        .await
        .unwrap();
    assert!(claim().await.unwrap().is_empty());

    let (front, number) = handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            assert!(owner.resume_setup_wait()?);
            let front = owner.front().ok_or("missing resumed input")?;
            assert!(owner.grant_front(&front)?);
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("not claimed")?;
            Ok((front, owner.claim_number()))
        })
        .await
        .unwrap();
    let (settled, handed_off) = tokio::sync::oneshot::channel();
    let mailbox = handle.clone();
    agy_screen_asks_permission_first(
        move || {
            tokio::spawn(async move {
                let taken = mailbox.v2_request(move |slot| {
                    let owner = slot.as_mut().ok_or("no owner")?;
                    assert!(owner.hand_off_claimed((&front, number), 0).is_ok());
                    assert!(owner.front().is_none());
                    Ok(())
                });
                let _ = settled.send(taken.await);
            });
        },
        async {
            drain(&pool, &handle, "claude", CHANNEL, None)
                .await
                .unwrap();
            assert!(
                claim().await.unwrap().is_empty(),
                "notice removed before permission was granted"
            );
        },
    )
    .await;
    handed_off.await.unwrap().unwrap();
    drop((handle, registry));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle.v2_adopt(file, "setup".into()).await.unwrap();
    for _ in 0..2 {
        drain(&pool, &handle, "claude", CHANNEL, None)
            .await
            .unwrap();
    }
    let rows = claim().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<i64, _>("id"), id);
    assert_eq!(
        rows[0].get::<String, _>("reason_code"),
        "retained.setup.clear"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_setup_notice_is_removed_once_only_after_its_input_was_delivered_pg() {
    use crate::db::message_outbox::{claim_pending, holds_lease, routine_incident::Lease, settle};
    use sqlx::Row;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let file = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude")
        .join("setup")
        .join(format!("{CHANNEL}.json"));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle.v2_adopt(file.clone(), "setup".into()).await.unwrap();
    admit(&handle, item(1, &[1], None), "held-first").await;
    admit(&handle, item(2, &[2], None), "held-newest").await;
    exhaust_setup(&handle).await;
    assert_eq!(drain(&pool, &handle, "claude", CHANNEL, None).await, Ok(1));
    let claim = || claim_pending(&pool, "test-relay", 60, ("fixture", 60));
    let rows = claim().await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(
        row.get::<String, _>("session_key")
            .starts_with(&format!("retained.resend:{}:", BASE + 2))
    );
    let id = row.get("id");
    let lease = |at| Lease {
        id,
        claim_owner: "test-relay",
        claimed_at: at,
    };
    let posting = lease(row.get("claimed_at"));
    assert!(holds_lease(&pool, posting).await.unwrap());
    assert!(settle(&pool, posting, "sent", None, 0, None).await.unwrap());

    drop((handle, registry));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle.v2_adopt(file, "setup".into()).await.unwrap();
    exhaust_setup(&handle).await;
    drain(&pool, &handle, "claude", CHANNEL, None)
        .await
        .unwrap();
    assert!(claim().await.unwrap().is_empty());
    handle.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        owner.resume_waiting()?;
        let identity = serde_json::from_value(json!({"nonce":"older","provider":"claude",
            "target":{"host":"tmux","owner":"notice-older","root":"/test","execution_nonce":"e"},
            "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}))
            .map_err(|e| e.to_string())?;
        let key=owner.reserve_unit(identity,|i|(i.message_id==BASE+1).then(||(String::new(),i.text.clone())))?;
        drop(owner.arm(&key,1)?);
        owner.settle(&key,true,2)
    }).await.unwrap();
    drain(&pool, &handle, "claude", CHANNEL, None)
        .await
        .unwrap();
    assert!(claim().await.unwrap().is_empty());
    attempt(&handle, "newest", Some(true)).await;
    for _ in 0..2 {
        drain(&pool, &handle, "claude", CHANNEL, None)
            .await
            .unwrap();
    }
    let rows = claim().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<i64, _>("id"), id);
    assert_eq!(
        rows[0].get::<String, _>("reason_code"),
        "retained.setup.clear"
    );
    assert!(
        settle(
            &pool,
            lease(rows[0].get("claimed_at")),
            "sent",
            None,
            0,
            None
        )
        .await
        .unwrap()
    );
    drain(&pool, &handle, "claude", CHANNEL, None)
        .await
        .unwrap();
    assert!(claim().await.unwrap().is_empty());
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn owed_notices_post_once_by_kind_and_a_local_submit_owes_none_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let root = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
    let file = root
        .join("claude")
        .join("notice")
        .join(format!("{CHANNEL}.json"));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle
        .v2_adopt(file.clone(), "notice".into())
        .await
        .unwrap();
    admit(&handle, item(1, &[1], None), "notice-1").await;
    attempt(&handle, "unconfirmed", Some(false)).await;
    admit(&handle, item(2, &[1, 2], Some("quoted")), "notice-2").await;
    admit(&handle, item(3, &[3], None), "notice-3").await;
    attempt(&handle, "submitted", Some(true)).await;

    assert_eq!(
        drain(&pool, &handle, "claude", CHANNEL, None)
            .await
            .unwrap(),
        2
    );
    let posted = posts(&pool).await;
    assert_eq!(
        posted.len(),
        2,
        "one per retained original, none for the local submit: {posted:?}"
    );
    assert!(
        posted[0]
            .0
            .contains("보낸 글이 전달됐는지 확인하지 못했어요."),
        "{posted:?}"
    );
    assert!(
        posted[1].0.contains("필요한 새 부분을 따로 보내 주세요"),
        "{posted:?}"
    );
    assert!(posted.iter().all(|post| post.2 == "retained_input_notice"));
    let snapshot = handle
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap();
    let opaque_unsent = snapshot["retained_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["disposition"] == "opaque_unsent")
        .expect("the overlapping attemptless original is retained");
    assert!(opaque_unsent["input"]["attempt"].is_null());
    assert_eq!(opaque_unsent["notice"]["enqueued"], true);
    assert_eq!(
        drain(&pool, &handle, "claude", CHANNEL, None)
            .await
            .unwrap(),
        0,
        "both retained originals have acknowledged notices"
    );
    assert_eq!(
        posts(&pool).await,
        posted,
        "no outbox row changes or additions"
    );

    let restarted = ChannelMailboxRegistry::default();
    let handle = restarted.handle(ChannelId::new(CHANNEL));
    handle
        .v2_adopt(file.clone(), "notice".into())
        .await
        .unwrap();
    let restored = handle
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap();
    let restored_opaque = restored["retained_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["input"]["identity"] == opaque_unsent["input"]["identity"])
        .expect("the same retained original survives adoption");
    assert_eq!(restored_opaque["notice"]["enqueued"], true);
    assert_eq!(
        restored_opaque, opaque_unsent,
        "adoption preserves the receipt"
    );
    let recovered = super::super::recovery::recover_owner(
        &handle,
        (file, "notice".into()),
        Some((&pool, None)),
        ("claude", CHANNEL, 10_000),
    );
    assert_eq!(
        recovered.await,
        Ok(0),
        "recovery preserves acknowledged notices"
    );
    assert_eq!(posts(&pool).await, posted, "a restart posts nothing twice");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_restart_retains_an_expired_unsettled_head_and_posts_its_notice_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let root = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
    let file = root
        .join("claude")
        .join("expired")
        .join(format!("{CHANNEL}.json"));
    let before = ChannelMailboxRegistry::default();
    let handle = before.handle(ChannelId::new(CHANNEL));
    handle
        .v2_adopt(file.clone(), "expired".into())
        .await
        .unwrap();
    admit(&handle, item(1, &[1], None), "expired-1").await;
    attempt(&handle, "expired", None).await;
    drop((handle, before));

    let restarted = ChannelMailboxRegistry::default();
    let handle = restarted.handle(ChannelId::new(CHANNEL));
    let recovered = super::super::recovery::recover_owner(
        &handle,
        (file, "expired".into()),
        Some((&pool, None)),
        ("claude", CHANNEL, 40_000),
    );
    assert_eq!(recovered.await, Ok(1));
    let snapshot = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
    let snapshot = snapshot.await.unwrap();
    assert!(snapshot["head_injection"].is_null(), "{snapshot}");
    assert_eq!(
        snapshot["retained_inputs"].as_array().map(Vec::len),
        Some(1),
        "{snapshot}"
    );
    let posted = posts(&pool).await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(
        posted[0]
            .0
            .contains("보낸 글이 전달됐는지 확인하지 못했어요."),
        "{posted:?}"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_refusal_notice_enqueued_before_a_crash_is_reused_after_restart_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let root = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
    let file = (root.join("claude").join("held")).join(format!("{CHANNEL}.json"));
    let before = ChannelMailboxRegistry::default();
    let handle = before.handle(ChannelId::new(CHANNEL));
    handle.v2_adopt(file.clone(), "held".into()).await.unwrap();
    let context = json!({"origin":"headless","source":"imessage",
        "metadata":{"human_input":{"origin_id":"o-held"}}});
    let ticket = handle.v2_admit_ticket_with_context(item(1, &[1], None), "held-1".into(), context);
    ticket.await.unwrap();
    let refused = handle.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no owner")?;
        let front = owner.front().ok_or("no front")?;
        owner.hold_readiness(&front, "missing_launch", 1_000)?;
        owner.tick(11_000)?;
        let owed = owner.owed_drops();
        assert_eq!(
            owed[0].outcome,
            crate::db::turns::TerminalOutcome::Failed,
            "{owed:?}"
        );
        Ok(owner.json()?["refused_fronts"][0].clone())
    });
    let refused = refused.await.unwrap();
    let enqueue = crate::services::chat::queue::retained_notice::enqueue;
    enqueue(&pool, "claude", CHANNEL, "held", &refused, None)
        .await
        .unwrap();
    drop((handle, before));

    let restarted = ChannelMailboxRegistry::default();
    let handle = restarted.handle(ChannelId::new(CHANNEL));
    let recovered = super::super::recovery::recover_owner(
        &handle,
        (file, "held".into()),
        Some((&pool, None)),
        ("claude", CHANNEL, 12_000),
    );
    assert_eq!(recovered.await, Ok(1));
    let posted = posts(&pool).await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].1, "refused.readiness_unproven");
    let snapshot = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
    let snapshot = snapshot.await.unwrap();
    assert_eq!(
        snapshot["refused_fronts"][0]["notice"]["enqueued"], true,
        "{snapshot}"
    );
    assert!(
        snapshot["items"].as_array().is_none_or(Vec::is_empty),
        "{snapshot}"
    );
    assert!(
        !snapshot.to_string().contains("input 1"),
        "no body is kept or requeued"
    );
    assert_eq!(
        drain(&pool, &handle, "claude", CHANNEL, None)
            .await
            .unwrap(),
        0
    );
    pool.close().await;
    db.drop().await;
}

fn delivering(mailbox: &ChannelMailboxHandle, handed: Arc<Mutex<Vec<u64>>>) -> Arc<Drive> {
    let at = mailbox.clone();
    let handoff: super::super::drive::Handoff = Arc::new(move |front| {
        let (mailbox, handed) = (at.clone(), handed.clone());
        Box::pin(async move {
            handed.lock().unwrap().push(front.1.message_id);
            let claim = claim_turn(&mailbox, front.1.message_id, &front).await?;
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let prepared = PreparedPayload {
                frame: front.1.text.clone(),
                sources: vec![],
                attempt: json!({"nonce":nonce,"provider":"claude",
                    "target":{"host":"herdr_core","owner":"notice-drive","root":"/n","execution_nonce":nonce},
                    "source":{"kind":"pre_source","expected_session_id":null,
                        "expected_transcript":null,"binding_watermark":null}}),
            };
            let leaf: Leaf = Box::new(|_| Ok(Completion::Submitted));
            submit_front(&mailbox, claim, prepared, Arc::new(|| 10_000), leaf)
                .await?
                .for_handoff()
        })
    });
    Arc::new(Drive {
        shutdown: None,
        notice: None,
        mailbox: mailbox.clone(),
        channel: CHANNEL,
        handoff,
        settled: None,
    })
}

async fn expire_unattempted_start_wait(handle: &ChannelMailboxHandle) {
    handle
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            assert!(owner.grant_front(&front)?);
            owner.open_episode(&front, 1_000);
            owner.hold_refused_start(&front)?;
            owner.tick(601_000)
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn expired_unattempted_input_leaves_boot_idle_and_the_next_input_delivers_once_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::turn_orchestrator::{QueuePersistenceContext, v2_channels, v2_queue};

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _policy = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(CHANNEL);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(CHANNEL);
    let provider = ProviderKind::Claude;
    let token = "expired-start-wait";
    let persistence = QueuePersistenceContext::new(&provider, token, None);
    let queue = v2_queue(&persistence, channel).unwrap();
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(channel);
    handle
        .v2_adopt(queue.0.clone(), queue.1.clone())
        .await
        .unwrap();
    admit(&handle, item(1, &[1], None), "expired-1").await;
    expire_unattempted_start_wait(&handle).await;
    assert_eq!(drain(&pool, &handle, "claude", CHANNEL, None).await, Ok(1));
    drop((handle, registry));

    assert!(!v2_channels(&provider, token).contains(&channel));

    let restart = ChannelMailboxRegistry::default();
    let handle = restart.handle(channel);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        super::super::recovery::recover_owner(
            &handle,
            queue,
            Some((&pool, None)),
            ("claude", CHANNEL, 602_000)
        )
        .await,
        Ok(0)
    );
    admit(&handle, item(2, &[2], None), "expired-2").await;
    let handed = Arc::new(Mutex::new(Vec::new()));
    let drive = delivering(&handle, handed.clone());
    wake(drive.clone());
    wake(drive);
    crate::test_support::wait::poll_within(
        async || {
            let snapshot = handle
                .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
                .await?;
            let delivered = snapshot["terminal_identities"]
                .as_array()
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|entry| entry["identity"]["primary"] == BASE + 2)
                });
            delivered.then_some(()).ok_or_else(|| snapshot.to_string())
        },
        std::time::Duration::from_secs(5),
        "the next input settles after recovery",
    )
    .await
    .unwrap();
    assert_eq!(*handed.lock().unwrap(), [BASE + 2]);
    assert_eq!(posts(&pool).await.len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn expired_unattempted_wake_watch_keeps_its_failure_receipt_without_a_person_notice_pg() {
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    use crate::services::message_outbox::{
        OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
    };
    use crate::services::turn_orchestrator::{Waiting, waiting_origin};
    use sha2::{Digest, Sha256};

    let _policy = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(CHANNEL);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/expired-origin")
        .join(format!("{CHANNEL}.json"));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle
        .v2_adopt(path, "expired-origin".into())
        .await
        .unwrap();
    let origin = "expiry-wake-watch";
    let reason = "readiness_cap: start_unproven";
    let context = json!({"origin":"headless","source":"wake-watch",
        "metadata":{"human_input":{"origin_id":origin}}});
    let mut wake_watch = item(1, &[1], None);
    wake_watch.author_is_bot = true;
    handle
        .v2_admit_ticket_with_context(wake_watch.clone(), "expiry-auto".into(), context.clone())
        .await
        .unwrap();
    expire_unattempted_start_wait(&handle).await;
    let owed = waiting_origin("claude", CHANNEL, origin).unwrap();
    assert!(matches!(owed, Some(Waiting::Owed(ref receipt))
        if receipt.message_id == wake_watch.message_id
        && receipt.retained_reason.as_deref() == Some(reason)));
    drain(&pool, &handle, "claude", CHANNEL, None)
        .await
        .unwrap();
    assert!(
        posts(&pool).await.is_empty(),
        "an HTTP start did not ask a person to resend"
    );
    assert_eq!(waiting_origin("claude", CHANNEL, origin).unwrap(), None);
    let channels = [OriginChannel {
        provider: "claude".into(),
        channel_id: CHANNEL,
    }];
    let receipt = lookup(&pool, "expired-origin", origin, &channels)
        .await
        .unwrap();
    assert!(matches!(receipt, Some(InputResult::Retained(receipt))
        if receipt.turn_id == format!("discord:{CHANNEL}:{}", wake_watch.message_id)
        && receipt.retained_reason.as_deref() == Some(reason)));
    assert_eq!(
        handle
            .v2_admission_context(wake_watch, "expiry-auto".into())
            .await
            .unwrap(),
        Some(context)
    );

    admit(&handle, item(2, &[2], None), "expiry-person").await;
    expire_unattempted_start_wait(&handle).await;
    assert_eq!(drain(&pool, &handle, "claude", CHANNEL, None).await, Ok(1));
    let posted = posts(&pool).await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].0.contains("글을 전달하지 못해 원문을 보관했어요"));
    assert_eq!(posted[0].1, "retained.resend");
    let identity = (CHANNEL, BASE + 2, Some("retained_retry_required"));
    let digest = Sha256::digest(serde_json::to_vec(&identity).unwrap());
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        &pool,
        OutboxMessage {
            target: &format!("channel:{CHANNEL}"),
            content: "previous release",
            bot: "claude",
            source: "retained_input_notice",
            reason_code: Some("retained.unconfirmed"),
            session_key: Some(&format!("retained:{digest:x}")),
        },
    )
    .await
    .unwrap();
    assert_eq!(posts(&pool).await.len(), 1);
    let snapshot = handle
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap();
    let retained = snapshot["retained_inputs"].as_array().unwrap();
    assert_eq!(retained.len(), 2);
    for (index, entry) in retained.iter().enumerate() {
        assert_eq!(
            entry["input"]["original"]["text"],
            format!("input {}", index + 1)
        );
        assert!(entry["input"]["attempt"].is_null());
        assert_eq!(entry["disposition"], "known_not_sent");
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn expired_unattempted_http_without_origin_owes_one_retained_notice_pg() {
    let _policy = crate::services::claude_tui::owner_input::force_pre_key_hold_for_test(CHANNEL);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let path = crate::services::chat::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("claude/expired-http")
        .join(format!("{CHANNEL}.json"));
    let registry = ChannelMailboxRegistry::default();
    let handle = registry.handle(ChannelId::new(CHANNEL));
    handle.v2_adopt(path, "expired-http".into()).await.unwrap();
    let context = json!({"origin":"headless","source":"ha"});
    let mut input = item(1, &[1], None);
    input.author_is_bot = true;
    handle
        .v2_admit_ticket_with_context(input.clone(), "expired-http-ticket".into(), context)
        .await
        .unwrap();

    expire_unattempted_start_wait(&handle).await;
    assert!(
        handle
            .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops().is_empty()))
            .await
            .unwrap()
    );
    assert_eq!(drain(&pool, &handle, "claude", CHANNEL, None).await, Ok(1));
    assert_eq!(drain(&pool, &handle, "claude", CHANNEL, None).await, Ok(0));
    let posted = posts(&pool).await;
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(posted[0].2, "retained_input_notice");
    assert!(posted[0].0.contains("글을 전달하지 못해 원문을 보관했어요"));
    assert!(!posted[0].0.contains(input.text.as_str()));
    let snapshot = handle
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap();
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 0);
    let retained = snapshot["retained_inputs"].as_array().unwrap();
    assert_eq!(retained.len(), 1);
    assert_eq!(
        retained[0]["input"]["original"]["text"],
        input.text.as_str()
    );
    assert_eq!(retained[0]["disposition"], "known_not_sent");
    assert_eq!(retained[0]["notice"]["enqueued"], true);

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn told_retained_inputs_stay_and_an_untold_one_is_handed_on_once_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let root = crate::services::chat::runtime_store::discord_pending_queue_root().unwrap();
    let file = root.join("claude/requeue").join(format!("{CHANNEL}.json"));
    let adopt = || async {
        let registry = ChannelMailboxRegistry::default();
        let handle = registry.handle(ChannelId::new(CHANNEL));
        handle
            .v2_adopt(file.clone(), "requeue".into())
            .await
            .unwrap();
        (registry, handle)
    };
    for k in 1..=5_u64 {
        let (registry, handle) = adopt().await;
        if k == 1 {
            for n in 1..=6 {
                admit(&handle, item(n, &[n], None), &format!("requeue-{n}")).await;
            }
        }
        let attempt = json!({"nonce":format!("older-{k}"),"provider":"claude",
            "target":{"host":"tmux","owner":"notice-older","root":"/test","execution_nonce":"e"},
            "source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}});
        let reserved = handle.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let attempt = serde_json::from_value(attempt).map_err(|e| e.to_string())?;
            let unit = |i: &PendingQueueItem| {
                (i.message_id == BASE + k).then(|| (String::new(), i.text.clone()))
            };
            owner.reserve_unit(attempt, unit)?;
            owner.json()
        });
        let mut state = reserved.await.unwrap();
        drop((handle, registry));
        let head = state["head_injection"].take();
        state["items"].as_array_mut().unwrap().remove(0);
        state["retained_inputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({"input":head,
            "disposition":"known_not_sent",
            "reason":{"kind":"rejected","reason":"known_not_sent: vetoed: NotBusy"},
            "notice":{"kind":"retained_retry_required","enqueued":k < 5}}));
        std::fs::write(&file, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    }
    let told = |snapshot: &serde_json::Value| {
        let all = snapshot["retained_inputs"].as_array().unwrap().clone();
        all.into_iter()
            .filter(|r| r["notice"]["enqueued"] == true)
            .collect::<Vec<_>>()
    };
    let queued = |snapshot: &serde_json::Value| -> Vec<u64> {
        let items = snapshot["items"].as_array().unwrap().iter();
        items
            .map(|i| i["message_id"].as_u64().unwrap() - BASE)
            .collect()
    };
    let before = told(&serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap());
    assert_eq!(before.len(), 4);
    let mut last = None;
    for (boot, now) in [(0, 10_000_u64), (1, 10_000 + 86_400_000)] {
        let (registry, handle) = adopt().await;
        let queue = (file.clone(), "requeue".into());
        let recovered = super::super::recovery::recover_owner(
            &handle,
            queue,
            Some((&pool, None)),
            ("claude", CHANNEL, now),
        );
        assert_eq!(recovered.await, Ok(0), "boot {boot}: nothing owed");
        if boot == 1 {
            let persistence = crate::services::turn_orchestrator::QueuePersistenceContext::new(
                &crate::domain::provider::ProviderKind::Claude,
                "",
                None,
            );
            let cancelled = handle
                .cancel_queued_primary_message(MessageId::new(BASE + 6), persistence)
                .await;
            assert_eq!(
                cancelled.removed.map(|r| r.message_id.get()),
                Some(BASE + 6)
            );
        }
        let snapshot = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        let snapshot = snapshot.await.unwrap();
        assert_eq!(
            told(&snapshot),
            before,
            "boot {boot}: told inputs unchanged"
        );
        let expected: &[u64] = if boot == 0 { &[5, 6] } else { &[5] };
        assert_eq!(queued(&snapshot), expected, "boot {boot}: {snapshot}");
        last = Some((registry, handle));
    }
    let (_registry, handle) = last.unwrap();
    let handed = Arc::new(Mutex::new(Vec::new()));
    let mut drive = delivering(&handle, handed.clone());
    let (finished, mut passes) = tokio::sync::mpsc::unbounded_channel();
    Arc::get_mut(&mut drive).unwrap().settled = Some(Arc::new(move || {
        let _ = finished.send(());
        Box::pin(async {})
    }));
    for millis in [5_000, 200] {
        wake(drive.clone());
        tokio::time::timeout(std::time::Duration::from_millis(millis), passes.recv())
            .await
            .unwrap()
            .unwrap();
        let snapshot = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
        assert!(queued(&snapshot.await.unwrap()).is_empty());
    }
    assert_eq!(*handed.lock().unwrap(), [BASE + 5]);
    let snapshot = handle.v2_request(|slot| slot.as_ref().ok_or("no owner")?.json());
    assert_eq!(told(&snapshot.await.unwrap()), before);
    let notified = super::super::notice::drain(&pool, &handle, "claude", CHANNEL, None).await;
    assert_eq!(notified, Ok(0));
    assert_eq!(
        posts(&pool).await,
        Vec::<(String, String, String)>::new(),
        "no ask, no correction"
    );
    pool.close().await;
    db.drop().await;
}
