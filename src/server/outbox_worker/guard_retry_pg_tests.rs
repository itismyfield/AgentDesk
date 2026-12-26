use super::claim::claim_pending_message_outbox_batch_pg;
use super::settle::MessageOutboxFailureAction;
use super::*;
use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody, output};
use crate::services::message_outbox::{self, OutboxMessage};

#[tokio::test]
async fn output_origin_guard_database_error_retries_after_json_read_pg() {
    for stamped in [false, true] {
        let (_db, pool, origin) =
            output::tests::fixture(if stamped { "72280700" } else { "72280709" }).await;
        let mut tx = pool.begin().await.unwrap();
        let message = OutboxMessage {
            target: "channel:72280700",
            content: "guard recovery answer",
            bot: "notify",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key: Some(if stamped {
                "guard-retry-stamped"
            } else {
                "guard-retry-unstamped"
            }),
        };
        let id = if stamped {
            output::enqueue_on_tx(&mut tx, message, &origin.seal(message.content))
                .await
                .unwrap()
        } else {
            message_outbox::enqueue_outbox_pg_on_tx_with_ttl(&mut tx, message, 0)
                .await
                .unwrap()
                .unwrap()
        };
        tx.commit().await.unwrap();
        let mock = super::origin_fixture::Discord::new().await;
        let registry = mock.registry().await;
        let pool = Arc::new(pool);
        let mut barrier = pool.begin().await.unwrap();
        let barrier_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *barrier)
            .await
            .unwrap();
        custody::lock(&mut barrier, &OwnerIdentity::new("claude", "72280700"))
            .await
            .unwrap();
        let draining_pool = pool.clone();
        let task = tokio::spawn(async move {
            drain_message_outbox_once(&draining_pool, &registry, "guard-retry-consumer").await
        });
        let pid = crate::test_support::wait::poll_within(async || {
                let pid: Option<i32> = sqlx::query_scalar("SELECT pid FROM pg_stat_activity WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid)) AND query LIKE '%pg_advisory_xact_lock%' LIMIT 1")
                    .bind(barrier_pid).fetch_optional(pool.as_ref()).await.unwrap();
                pid.ok_or_else(|| "consumer has not reached guard lock after reading saved JSON".into())
        }, std::time::Duration::from_secs(15), "consumer guard lock after reading saved JSON").await.expect("consumer must reach guard lock after reading saved JSON");
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT pg_terminate_backend($1)")
                .bind(pid)
                .fetch_one(pool.as_ref())
                .await
                .unwrap()
        );
        barrier.rollback().await.unwrap();
        assert_eq!(task.await.unwrap(), 1);
        let (status, retries, claimed): (String, i64, Option<String>) =
            sqlx::query_as("SELECT status,retry_count,claim_owner FROM message_outbox WHERE id=$1")
                .bind(id)
                .fetch_one(pool.as_ref())
                .await
                .unwrap();
        assert_eq!(
            status, "pending",
            "database failure must retain worker retry, stamped={stamped}"
        );
        assert_eq!(retries, 1);
        assert!(claimed.is_none());
        assert!(mock.posts().is_empty());
        sqlx::query("UPDATE message_outbox SET next_attempt_at=NOW() WHERE id=$1")
            .bind(id)
            .execute(pool.as_ref())
            .await
            .unwrap();
        let registry = mock.registry().await;
        assert_eq!(
            drain_message_outbox_once(&pool, &registry, "recovered-consumer").await,
            1
        );
        assert_eq!(
            mock.posts().len(),
            1,
            "recovered guard must perform one actual POST, stamped={stamped}"
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(pool.as_ref())
            .await
            .unwrap();
        assert_eq!(status, "sent");
    }
}

#[tokio::test]
async fn output_origin_confirmed_denials_remain_held_on_real_drain_pg() {
    for kind in ["revoked", "unstamped", "malformed"] {
        let (_db, pool, origin) = output::tests::fixture("72280700").await;
        let mut tx = pool.begin().await.unwrap();
        let message = OutboxMessage {
            target: "channel:72280700",
            content: "denied answer",
            bot: "notify",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key: None,
        };
        let id = if kind == "unstamped" {
            message_outbox::enqueue_outbox_pg_on_tx_with_ttl(&mut tx, message, 0)
                .await
                .unwrap()
                .unwrap()
        } else {
            output::enqueue_on_tx(&mut tx, message, &origin.seal(message.content))
                .await
                .unwrap()
        };
        tx.commit().await.unwrap();
        if kind == "revoked" {
            output::tests::revoke(&pool, &origin).await;
        }
        if kind == "malformed" {
            sqlx::query(
                "UPDATE message_outbox SET output_origin='{\"origin\":{}}'::jsonb WHERE id=$1",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mock = super::origin_fixture::Discord::new().await;
        assert_eq!(
            drain_message_outbox_once(
                &Arc::new(pool.clone()),
                &mock.registry().await,
                "denial-consumer"
            )
            .await,
            1
        );
        let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            status, "held",
            "confirmed {kind} denial must not enter retry"
        );
        assert!(mock.posts().is_empty());
    }
}

fn message(reason: &str) -> OutboxMessage<'_> {
    OutboxMessage {
        target: "channel:7001",
        content: "unchanged text 한국어",
        bot: "notify",
        source: "headless_turn",
        reason_code: Some(reason),
        session_key: None,
    }
}

#[tokio::test]
async fn text_claims_keep_id_order_and_a_stale_lease_is_reclaimed_with_the_same_delivery_id_pg() {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_outbox_claim",
        "outbox claim lease",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let exact = |reason| {
        message_outbox::enqueue_outbox_pg_with_exact_origin(
            &pool,
            message(reason),
            "exact-key",
            None,
            None,
            None,
        )
    };
    let message_outbox::OutboxEnqueueOutcome::Enqueued { id: first } =
        exact("exact").await.unwrap()
    else {
        panic!("the first exact enqueue must store a row");
    };
    assert_eq!(
        exact("changed rendering").await.unwrap(),
        message_outbox::OutboxEnqueueOutcome::Enqueued { id: first }
    );
    let mut ids = vec![first];
    for index in 1..12 {
        let reason = format!("text-{index}");
        ids.push(
            message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
                &pool,
                message(&reason),
            )
            .await
            .unwrap(),
        );
    }
    let mut batches = Vec::new();
    for _ in 0..3 {
        let batch = claim_pending_message_outbox_batch_pg(&pool, "before-restart").await;
        batches.push(batch.iter().map(|row| row.id).collect::<Vec<_>>());
        if batches.len() == 1 {
            let retry = MessageOutboxFailureAction::Retry {
                retry_count: 1,
                backoff_secs: 3600,
            };
            assert!(settle::settle_outbox_lease_pg(&pool, &batch[1], Some(("lost", retry))).await);
        }
    }
    assert_eq!(batches, [ids[..10].to_vec(), ids[10..].to_vec(), vec![]]);
    sqlx::query("UPDATE message_outbox SET next_attempt_at=NOW() WHERE id=$1")
        .bind(ids[1])
        .execute(&pool)
        .await
        .unwrap();
    let held = claim_pending_message_outbox_batch_pg(&pool, "after-restart").await;
    assert_eq!(held.iter().map(|row| row.id).collect::<Vec<_>>(), [ids[1]]);
    sqlx::query("UPDATE message_outbox SET claimed_at=NOW()-INTERVAL '1 day' WHERE id=$1")
        .bind(ids[1])
        .execute(&pool)
        .await
        .unwrap();
    let reclaimed = claim_pending_message_outbox_batch_pg(&pool, "stale-restart").await;
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].delivery_ids(), held[0].delivery_ids());
    assert!(!settle::settle_outbox_lease_pg(&pool, &held[0], None).await);
    assert!(settle::settle_outbox_lease_pg(&pool, &reclaimed[0], None).await);
    pool.close().await;
    db.drop().await;
}
