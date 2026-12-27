use super::super::*;
use super::settle::settle_outbox_lease_pg;
use crate::services::message_outbox::*;

async fn image_pool() -> (crate::db::dispatch_test_db::DispatchPostgresTestDb, PgPool) {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_outbox_image",
        "outbox image transport",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    (db, pool)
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

fn image() -> OutboxAttachment<'static> {
    OutboxAttachment {
        filename: "image.png",
        content_type: "image/png",
        data: b"\x89PNG\r\n\x1a\n\0\xffpreserved-binary",
    }
}

#[tokio::test]
async fn image_outbox_paths_preserve_retry_restart_and_dedupe_pg() {
    let (db, pool) = image_pool().await;
    let mut tx = pool.begin().await.unwrap();
    let persistent =
        enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("persistent"), Some(image()))
            .await
            .unwrap();
    tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let duplicate = enqueue_outbox_pg_with_attachment_on_tx(
        &mut tx,
        message("persistent"),
        Some(OutboxAttachment {
            data: b"replacement must not win",
            ..image()
        }),
    )
    .await
    .unwrap();
    assert_eq!(persistent, duplicate, "retry must reuse the durable row");
    let ttl = enqueue_outbox_pg_on_tx_with_ttl_and_attachment_for_test(
        &mut tx,
        message("ttl"),
        300,
        Some(image()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        enqueue_outbox_pg_on_tx_with_ttl_and_attachment_for_test(
            &mut tx,
            message("ttl"),
            300,
            Some(image())
        )
        .await
        .unwrap()
        .is_none()
    );
    tx.commit().await.unwrap();
    let exact = enqueue_outbox_pg_with_exact_origin(
        &pool,
        message("exact"),
        "image-exact-key",
        None,
        Some(image()),
        None,
        None,
    )
    .await
    .unwrap();
    let again = enqueue_outbox_pg_with_exact_origin(
        &pool,
        message("changed exact rendering"),
        "image-exact-key",
        None,
        Some(image()),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(exact, again);
    let enqueue_racer = || async {
        let mut tx = pool.begin().await.unwrap();
        let id =
            enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("concurrent"), Some(image()))
                .await
                .unwrap();
        tx.commit().await.unwrap();
        id
    };
    let (left, right) = tokio::join!(enqueue_racer(), enqueue_racer());
    assert_eq!(
        left, right,
        "competing image producers must reuse the existing UNIQUE dedupe winner"
    );

    let mut tx = pool.begin().await.unwrap();
    enqueue_outbox_pg_on_tx_with_ttl_and_attachment_for_test(
        &mut tx,
        message("plain"),
        0,
        Some(image()),
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    let mut claimed = Vec::new();
    for _ in 0..5 {
        let batch = claim_pending_message_outbox_batch_pg(&pool, "before-restart").await;
        assert_eq!(batch.len(), 1, "image claim batch must contain one payload");
        claimed.extend(batch);
    }
    assert_eq!(claimed.len(), 5);
    for row in &claimed {
        let attachment = row.attachment.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(
            attachment.data,
            image().data,
            "claim must preserve every binary byte"
        );
        assert_eq!(attachment.filename, image().filename);
        assert_eq!(attachment.content_type, image().content_type);
        let cloned = row.clone();
        assert!(
            Arc::ptr_eq(
                attachment,
                cloned.attachment.as_ref().unwrap().as_ref().unwrap()
            ),
            "retry bookkeeping must share the upload buffer"
        );
    }
    let first = claimed.iter().find(|r| r.id == persistent).unwrap();
    let ids = first.delivery_ids();
    let retry = MessageOutboxFailureAction::Retry {
        retry_count: 1,
        backoff_secs: 0,
    };
    assert!(settle_outbox_lease_pg(&pool, first, Some(("lost response", retry))).await);
    let retry = claim_pending_message_outbox_batch_pg(&pool, "after-restart").await;
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].id, persistent);
    assert_eq!(retry[0].delivery_ids(), ids);
    assert_eq!(
        retry[0].attachment.as_ref().unwrap().as_ref().unwrap().data,
        image().data
    );
    let mut lease_tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('agentdesk.outbox_image_consumer_v1', 'enabled', true)")
        .execute(&mut *lease_tx)
        .await
        .unwrap();
    sqlx::query("UPDATE message_outbox SET claimed_at=NOW()-INTERVAL '1 day' WHERE id=$1")
        .bind(persistent)
        .execute(&mut *lease_tx)
        .await
        .unwrap();
    lease_tx.commit().await.unwrap();
    let reclaimed = claim_pending_message_outbox_batch_pg(&pool, "stale-restart").await;
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].delivery_ids(), ids);
    assert!(!settle_outbox_lease_pg(&pool, &retry[0], None).await);
    let exhausted = MessageOutboxFailureAction::Fail { retry_count: 6 };
    assert!(
        settle_outbox_lease_pg(&pool, &reclaimed[0], Some(("retry exhausted", exhausted))).await
    );
    assert_ne!(persistent, ttl);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn image_prod_options_and_sent_cleanup_preserve_sentinel_pg() {
    let (db, pool) = image_pool().await;
    let mut tx = pool.begin().await.unwrap();
    let id =
        enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("sent-cleanup"), Some(image()))
            .await
            .unwrap();
    tx.commit().await.unwrap();
    let claimed = claim_pending_message_outbox_batch_pg(&pool, "image-options").await;
    assert_eq!(claimed.len(), 1);
    let row = &claimed[0];
    let expected = row.attachment.as_ref().unwrap().as_ref().unwrap();
    let options = outbox_actionable_delivery::delivery_options(row).unwrap();
    assert!(
        options
            .image_attachment
            .as_ref()
            .is_some_and(|image| Arc::ptr_eq(image, expected)),
        "prod delivery options must preserve the claimed image Arc"
    );
    assert!(options.trusted_internal_outbox);
    let mut stale = row.clone();
    stale.claim_owner = "stale-owner".into();
    assert!(!settle_outbox_lease_pg(&pool, &stale, None).await);
    let before: bool =
        sqlx::query_scalar("SELECT attachment_data IS NOT NULL FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(before, "stale lease must retain image bytes");
    assert!(settle_outbox_lease_pg(&pool, row, None).await);
    let cleared: bool = sqlx::query_scalar("SELECT status='sent' AND attachment_filename IS NULL AND attachment_content_type IS NULL AND attachment_data IS NULL AND dedupe_key IS NOT NULL AND dedupe_expires_at IS NULL FROM message_outbox WHERE id=$1").bind(id).fetch_one(&pool).await.unwrap();
    assert!(
        cleared,
        "sent image must clear its triplet and retain the permanent dedupe sentinel"
    );
    let repeated =
        enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, message("sent-cleanup"))
            .await
            .unwrap();
    assert_eq!(id, repeated);
    let mut tx = pool.begin().await.unwrap();
    let failed_id =
        enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("failed-preserve"), Some(image()))
            .await
            .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE message_outbox SET retry_count=100 WHERE id=$1")
        .bind(failed_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        drain_message_outbox_batch_once(&pool, Some("failed-image"), |_| async {
            ("500 Internal Server Error".into(), "retry exhausted".into())
        })
        .await,
        1
    );
    let retained: bool = sqlx::query_scalar(
        "SELECT status='failed' AND attachment_data=$2 FROM message_outbox WHERE id=$1",
    )
    .bind(failed_id)
    .bind(image().data)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(retained, "failed image must keep bytes");
    pool.close().await;
    db.drop().await;
}

async fn enqueue_kinds(pool: &PgPool, prefix: &str, kinds: &str) -> Vec<i64> {
    let mut ids = Vec::new();
    for (index, kind) in kinds.chars().enumerate() {
        let reason = format!("{prefix}-{index}");
        let mut tx = pool.begin().await.unwrap();
        let attachment = (kind == 'i').then(image);
        ids.push(
            enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message(&reason), attachment)
                .await
                .unwrap(),
        );
        tx.commit().await.unwrap();
    }
    ids
}

async fn claim_ids(pool: &PgPool) -> Vec<i64> {
    claim_pending_message_outbox_batch_pg(pool, "order-owner")
        .await
        .iter()
        .map(|row| row.id)
        .collect()
}

#[tokio::test]
async fn claim_batches_are_id_prefixes_ending_before_second_image_pg() {
    let (db, pool) = image_pool().await;
    let ids = enqueue_kinds(&pool, "iit", "iit").await;
    assert_eq!(
        claim_ids(&pool).await,
        ids[..1],
        "text must not overtake img2"
    );
    assert_eq!(claim_ids(&pool).await, ids[1..]);
    let ids = enqueue_kinds(&pool, "titit", "titit").await;
    assert_eq!(claim_ids(&pool).await, ids[..3]);
    assert_eq!(claim_ids(&pool).await, ids[3..]);
    assert!(claim_ids(&pool).await.is_empty());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn stale_processing_reclaim_follows_the_same_prefix_rule_pg() {
    let (db, pool) = image_pool().await;
    let ids = enqueue_kinds(&pool, "stale", "iit").await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('agentdesk.outbox_image_consumer_v1', 'enabled', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE message_outbox SET status='processing', claim_owner='dead', claimed_at=NOW() - INTERVAL '1 day' WHERE id = ANY($1)")
        .bind(vec![ids[0], ids[2]])
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(claim_ids(&pool).await, ids[..1]);
    assert_eq!(claim_ids(&pool).await, ids[1..]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn image_preflight_400_fails_first_attempt_pg() {
    let (db, pool) = image_pool().await;
    let mut tx = pool.begin().await.unwrap();
    let id =
        enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("permanent-error"), Some(image()))
            .await
            .unwrap();
    tx.commit().await.unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    assert_eq!(
        drain_message_outbox_batch_once(&pool, Some("invalid-preflight"), move |_| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { ("400 Bad Request".into(), "invalid binary content".into()) }
        })
        .await,
        1
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let result: (String, i64, bool) = sqlx::query_as(
        "SELECT status,retry_count,attachment_data IS NOT NULL FROM message_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        result,
        ("failed".into(), 0, true),
        "image 400 must fail on the first attempt and preserve bytes"
    );
    pool.close().await;
    db.drop().await;
}
