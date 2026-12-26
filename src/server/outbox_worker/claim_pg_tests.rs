use super::super::*;
use super::settle::settle_outbox_lease_pg;
use crate::services::message_outbox::*;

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
        enqueue_outbox_pg_with_exact_origin(&pool, message(reason), "exact-key", None, None, None)
    };
    let OutboxEnqueueOutcome::Enqueued { id: first } = exact("exact").await.unwrap() else {
        panic!("the first exact enqueue must store a row");
    };
    assert_eq!(
        exact("changed rendering").await.unwrap(),
        OutboxEnqueueOutcome::Enqueued { id: first }
    );
    let mut ids = vec![first];
    for index in 1..12 {
        let reason = format!("text-{index}");
        ids.push(
            enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, message(&reason))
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
            assert!(settle_outbox_lease_pg(&pool, &batch[1], Some(("lost", retry))).await);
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
    assert!(!settle_outbox_lease_pg(&pool, &held[0], None).await);
    assert!(settle_outbox_lease_pg(&pool, &reclaimed[0], None).await);
    pool.close().await;
    db.drop().await;
}
