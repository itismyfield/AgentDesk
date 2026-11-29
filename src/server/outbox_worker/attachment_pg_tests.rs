use super::super::*;
use crate::services::message_outbox::*;

type LegacyTextRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<Vec<u8>>,
);

async fn image_pool() -> (
    crate::dispatch::test_support::DispatchPostgresTestDb,
    PgPool,
) {
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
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
        source: "scheduled_message",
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
    let exact = enqueue_outbox_pg_with_exact_dedupe_and_attachment(
        &pool,
        message("exact"),
        "image-exact-key",
        None,
        Some(image()),
    )
    .await
    .unwrap();
    let again = enqueue_outbox_pg_with_exact_dedupe_and_attachment(
        &pool,
        message("changed exact rendering"),
        "image-exact-key",
        None,
        Some(image()),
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

    let staged = stage_outbox_pg_with_ttl_and_attachment_for_test(
        &pool,
        message("staged"),
        300,
        Some(image()),
    )
    .await
    .unwrap();
    assert!(activate_staged_outbox_pg(&pool, staged).await.unwrap());
    let mut tx = pool.begin().await.unwrap();
    enqueue_outbox_pg_on_tx_with_attachment(&mut tx, message("plain"), Some(image()))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut claimed = Vec::new();
    for _ in 0..6 {
        let batch =
            claim_pending_message_outbox_batch_pg(&pool, "before-restart", &ClaimScope::general())
                .await;
        assert_eq!(batch.len(), 1, "image claim batch must contain one payload");
        claimed.extend(batch);
    }
    assert_eq!(claimed.len(), 6);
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
    schedule_message_outbox_retry_pg(
        &pool,
        first.id,
        "lost response",
        1,
        0,
        &first.claim_owner,
        first.claimed_at,
    )
    .await
    .unwrap();
    let retry =
        claim_pending_message_outbox_batch_pg(&pool, "after-restart", &ClaimScope::general()).await;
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
    let reclaimed =
        claim_pending_message_outbox_batch_pg(&pool, "stale-restart", &ClaimScope::general()).await;
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].delivery_ids(), ids);
    assert!(matches!(
        mark_message_outbox_sent_pg(
            &pool,
            persistent,
            &retry[0].claim_owner,
            retry[0].claimed_at
        )
        .await,
        Err(MessageOutboxLeaseUpdateError::StaleLeaseLost { .. })
    ));
    let row = &reclaimed[0];
    mark_message_outbox_failed_pg(
        &pool,
        row.id,
        "retry exhausted",
        6,
        &row.claim_owner,
        row.claimed_at,
    )
    .await
    .unwrap();
    crate::services::message_outbox_recovery::redrive_failed_rows(
        &pool,
        &[persistent],
        "image-redrive",
        "test durable image replay",
        false,
    )
    .await
    .unwrap();
    let redriven =
        claim_pending_message_outbox_batch_pg(&pool, "redriven-worker", &ClaimScope::general())
            .await;
    assert_eq!(redriven.len(), 1);
    assert_eq!(redriven[0].id, persistent);
    assert_eq!(
        redriven[0]
            .attachment
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .data,
        image().data
    );
    assert_eq!(redriven[0].delivery_ids(), ids);
    assert_ne!(persistent, ttl);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn legacy_enqueue_wrappers_keep_null_attachment_bytes_pg() {
    let (db, pool) = image_pool().await;
    enqueue_outbox_pg_returning_id(&pool, message("default"))
        .await
        .unwrap();
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, message("persistent"))
        .await
        .unwrap();
    enqueue_outbox_pg_returning_outcome_with_exact_dedupe_and_cancel(
        &pool,
        message("exact"),
        "legacy-exact",
        None,
    )
    .await
    .unwrap();
    let mut tx = pool.begin().await.unwrap();
    enqueue_outbox_pg_on_tx_with_ttl(&mut tx, message("tx-ttl"), 0)
        .await
        .unwrap();
    enqueue_outbox_pg_on_tx(&mut tx, message("tx-plain"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    stage_outbox_pg_with_ttl(&pool, message("legacy-stage"), 300)
        .await
        .unwrap();
    let rows: Vec<LegacyTextRow> = sqlx::query_as("SELECT target,content,bot,source,attachment_filename,attachment_content_type,attachment_data FROM message_outbox ORDER BY id").fetch_all(&pool).await.unwrap();
    assert_eq!(rows.len(), 6, "all compatibility wrappers must execute");
    for row in rows {
        assert_eq!(
            (&*row.0, &*row.1, &*row.2, &*row.3),
            (
                message("x").target,
                message("x").content,
                message("x").bot,
                message("x").source
            )
        );
        assert_eq!(
            (row.4, row.5, row.6),
            (None, None, None),
            "legacy enqueue must forward None and preserve text-only bytes"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn outbox_image_constraints_reject_partial_and_oversized_rows_pg() {
    let (db, pool) = image_pool().await;
    let id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(&pool, message("constraints"))
        .await
        .unwrap();
    for mask in 1..7 {
        let error = sqlx::query("UPDATE message_outbox SET attachment_filename=$1,attachment_content_type=$2,attachment_data=$3 WHERE id=$4")
            .bind((mask&1!=0).then_some(image().filename)).bind((mask&2!=0).then_some(image().content_type)).bind((mask&4!=0).then_some(image().data)).bind(id)
            .execute(&pool).await.expect_err("partial outbox triplet must be rejected");
        assert_eq!(
            error.as_database_error().and_then(|e| e.constraint()),
            Some("message_outbox_attachment_complete")
        );
        let displayed = OutboxEnqueueError::from(error).to_string();
        assert!(
            !displayed.contains("Failing row") && !displayed.contains("89504e47"),
            "Display errors must redact PG DETAIL bytea prefixes"
        );
    }
    for size in [
        0,
        1,
        crate::db::scheduled_messages::MAX_IMAGE_BYTES,
        crate::db::scheduled_messages::MAX_IMAGE_BYTES + 1,
    ] {
        let result = sqlx::query("UPDATE message_outbox SET attachment_filename='image.png',attachment_content_type='image/png',attachment_data=$1 WHERE id=$2").bind(vec![42_u8;size]).bind(id).execute(&pool).await;
        assert_eq!(
            result.is_ok(),
            (1..=crate::db::scheduled_messages::MAX_IMAGE_BYTES).contains(&size),
            "outbox byte limit mismatch at {size}"
        );
    }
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
    let claimed =
        claim_pending_message_outbox_batch_pg(&pool, "image-options", &ClaimScope::general()).await;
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
    assert!(
        mark_message_outbox_sent_pg(&pool, id, "stale-owner", row.claimed_at)
            .await
            .is_err()
    );
    let before: bool =
        sqlx::query_scalar("SELECT attachment_data IS NOT NULL FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(before, "stale lease must retain image bytes");
    mark_message_outbox_sent_pg(&pool, id, &row.claim_owner, row.claimed_at)
        .await
        .unwrap();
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
    assert!(retained, "failed image must keep bytes for redrive");
    pool.close().await;
    db.drop().await;
}

/// Enqueues one row per kind (`i` image, `t` text) in id order.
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
    claim_pending_message_outbox_batch_pg(pool, "order-owner", &ClaimScope::general())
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
async fn claim_text_only_and_single_image_batches_keep_existing_shape_pg() {
    let (db, pool) = image_pool().await;
    for kinds in ["tit", "itt", "tti", "ttt"] {
        let ids = enqueue_kinds(&pool, kinds, kinds).await;
        assert_eq!(
            claim_ids(&pool).await,
            ids,
            "{kinds} claims every candidate"
        );
    }
    let ids = enqueue_kinds(&pool, "text-only", &"t".repeat(12)).await;
    assert_eq!(claim_ids(&pool).await, ids[..10]);
    assert_eq!(claim_ids(&pool).await, ids[10..]);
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
async fn image_claim_batch_budget_and_old_consumer_barrier_pg() {
    let (db, pool) = image_pool().await;
    let mut tx = pool.begin().await.unwrap();
    let first =
        enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("budget-first"), Some(image()))
            .await
            .unwrap();
    enqueue_outbox_pg_with_attachment_on_tx(&mut tx, message("budget-second"), Some(image()))
        .await
        .unwrap();
    enqueue_outbox_pg_on_tx(&mut tx, message("budget-text-one"))
        .await
        .unwrap();
    enqueue_outbox_pg_on_tx(&mut tx, message("budget-text-two"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let error = sqlx::query("UPDATE message_outbox SET status='processing', claim_owner='old', claimed_at=NOW() WHERE id=$1").bind(first).execute(&pool).await.unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("55000"),
        "old outbox consumer must never claim an image as text"
    );
    let batch =
        claim_pending_message_outbox_batch_pg(&pool, "budget-new", &ClaimScope::general()).await;
    assert_eq!(batch.len(), 1, "a second image ends the batch prefix");
    assert_eq!(batch[0].id, first);
    let second =
        claim_pending_message_outbox_batch_pg(&pool, "budget-next", &ClaimScope::general()).await;
    assert_eq!(second.len(), 3);
    assert_eq!(
        second
            .iter()
            .filter(|row| row.attachment.as_ref().unwrap().is_some())
            .count(),
        1
    );
    let claimed: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(mo) FROM message_outbox mo WHERE id=$1")
            .bind(first)
            .fetch_one(&pool)
            .await
            .unwrap();
    for (case, reclaim) in [
        (
            "owner and claimed_at",
            "UPDATE message_outbox SET claim_owner='old-reclaim', claimed_at=NOW() WHERE id=$1",
        ),
        (
            "owner only",
            "UPDATE message_outbox SET claim_owner='old-reclaim' WHERE id=$1",
        ),
        (
            "claimed_at only",
            "UPDATE message_outbox SET claimed_at=claimed_at-INTERVAL '1 second' WHERE id=$1",
        ),
    ] {
        let error = sqlx::query(reclaim)
            .bind(first)
            .execute(&pool)
            .await
            .expect_err(case);
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("55000"),
            "old outbox consumer reclaim ({case}) must be rejected"
        );
        let after: (serde_json::Value, String, Vec<u8>) = sqlx::query_as(
            "SELECT to_jsonb(mo), claim_owner, attachment_data FROM message_outbox mo WHERE id=$1",
        )
        .bind(first)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            after.0, claimed,
            "rejected reclaim ({case}) must leave the row unchanged"
        );
        assert_eq!(
            (after.1.as_str(), after.2.as_slice()),
            ("budget-new", image().data)
        );
    }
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

#[tokio::test]
async fn image_api_fire_outbox_authorized_wire_and_sent_cleanup_pg() {
    use axum::{Json, extract::State};
    use base64::Engine as _;
    use serde_json::json;
    let (db, pool) = image_pool().await;
    let config = crate::config::Config::default();
    let engine = crate::engine::PolicyEngine::new(&config).unwrap();
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
    let state = crate::server::routes::AppState {
        pg_pool: Some(pool.clone()),
        engine,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry: None,
        cluster_instance_id: None,
    };
    let body=serde_json::from_value(json!({"content":"body", "targetChannelId":"7001", "scheduledAt":(chrono::Utc::now()-chrono::Duration::seconds(1)).to_rfc3339(),
        "imageAttachment":{"filename":"image.png","contentType":"image/png","dataBase64":base64::engine::general_purpose::STANDARD.encode(image().data)}
    })).unwrap();
    let (status, Json(response)) =
        crate::server::routes::scheduled_messages::create_scheduled_message(
            State(state),
            Ok(Json(body)),
        )
        .await
        .unwrap();
    assert_eq!(status, axum::http::StatusCode::CREATED);
    let id = response["scheduledMessage"]["id"].as_str().unwrap();
    let mut fires = crate::db::scheduled_messages::claim_due_fires_pg(
        &pool,
        "image-e2e",
        true,
        10,
        300,
        chrono::Utc::now(),
    )
    .await
    .unwrap();
    assert_eq!(fires.len(), 1);
    crate::services::scheduled_messages::fire_claimed(
        &pool,
        None::<&crate::services::discord::health::HealthRegistry>,
        fires.pop().unwrap(),
        chrono::Utc::now(),
    )
    .await;
    let parent: String = sqlx::query_scalar("SELECT status FROM scheduled_messages WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(parent, "sent");
    let claimed =
        claim_pending_message_outbox_batch_pg(&pool, "image-e2e-outbox", &ClaimScope::general())
            .await;
    assert_eq!(claimed.len(), 1);
    let row = &claimed[0];
    let options = outbox_actionable_delivery::delivery_options(row).unwrap();
    let (correlation, semantic) = row.delivery_ids();
    let (status, _, payloads) =
        crate::services::discord::outbound::send_gate::deliver_options_on_wire(
            options,
            &row.content,
            &correlation,
            &semantic,
        )
        .await;
    assert_eq!(status, "200 OK");
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0].0["enforce_nonce"], true);
    assert!(
        payloads[0]
            .1
            .windows(image().data.len())
            .any(|part| part == image().data),
        "API image must reach the authorized binary upload unchanged"
    );
    mark_message_outbox_sent_pg(&pool, row.id, &row.claim_owner, row.claimed_at)
        .await
        .unwrap();
    let cleared:bool=sqlx::query_scalar("SELECT status='sent' AND attachment_data IS NULL AND dedupe_key IS NOT NULL FROM message_outbox WHERE id=$1").bind(row.id).fetch_one(&pool).await.unwrap();
    assert!(cleared);
    pool.close().await;
    db.drop().await;
}

/// The REST input policy may pick a runtime only for a fenced input-not-sent custody notice whose
/// provider is known; every other notice and the direct relays keep the channel-owner selection.
#[cfg(unix)]
mod custody_selection {
    use super::super::drain_message_outbox_once;
    use crate::services::discord::custody_owner_test_support::{
        OwnerRoot, ThreadDiscord, boot_notice_pass, install_standby_runtime, seed_input_episode,
    };
    use crate::services::discord::health::HealthRegistry;
    use crate::services::message_outbox::{self, OutboxMessage};
    use sqlx::PgPool;
    use std::sync::Arc;

    const T1: u64 = 72_281_020;
    const T2: u64 = 72_281_021;
    const P: u64 = 72_281_022;
    const SESSION: &str = "fixture-host:AgentDesk-claude-custody-scope-cc";

    async fn standby_allowing(channel: u64, pool: &PgPool) -> Arc<HealthRegistry> {
        let registry = Arc::new(HealthRegistry::new());
        install_standby_runtime(&registry, "claude", vec![channel], None, Some(pool.clone())).await;
        registry
    }

    /// Status, retry count and error text of one row.
    async fn state(pool: &PgPool, id: i64) -> (String, i64, String) {
        sqlx::query_as(
            "SELECT status, retry_count, COALESCE(error, '') FROM message_outbox WHERE id=$1",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn id_where(pool: &PgPool, column: &str, value: &str) -> i64 {
        let query = match column {
            "reason_code" => "SELECT id FROM message_outbox WHERE reason_code = $1",
            "target" => "SELECT id FROM message_outbox WHERE target = $1",
            other => panic!("unsupported column {other}"),
        };
        sqlx::query_scalar(query)
            .bind(value)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn other_notices(pool: &PgPool) -> [i64; 3] {
        let target = format!("channel:{T1}");
        let output = message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            pool,
            OutboxMessage {
                target: &target,
                content: "⚠️ 이 턴 출력 일부가 전달되지 않았을 수 있음.\n보존본: `fixture`",
                bot: "notify",
                source: "boot_custody_notice",
                reason_code: Some("boot_custody.notice"),
                session_key: Some("boot_custody/claude/output-fixture"),
            },
        );
        let output = output.await.unwrap();
        sqlx::query("UPDATE message_outbox SET custody_notice_validated = TRUE WHERE id = $1")
            .bind(output)
            .execute(pool)
            .await
            .unwrap();
        let reason = "lifecycle.context_compacted";
        let lifecycle = message_outbox::enqueue_lifecycle_notification_pg(
            pool,
            &target,
            Some(SESSION),
            reason,
            "🧹 compacted",
        );
        assert!(lifecycle.await.unwrap());
        let mut tx = pool.begin().await.unwrap();
        let completion = OutboxMessage {
            target: &target,
            content: "✅ fixture queue done",
            bot: "notify",
            source: "system",
            reason_code: None,
            session_key: Some(SESSION),
        };
        let completion = message_outbox::enqueue_session_notice_pg_on_tx(&mut tx, completion);
        let completion = completion.await.unwrap();
        tx.commit().await.unwrap();
        [
            output,
            id_where(pool, "reason_code", reason).await,
            completion,
        ]
    }

    #[tokio::test]
    async fn custody_selection_is_scoped_to_fenced_input_notice_pg() {
        let env = OwnerRoot::new();
        let db = crate::dispatch::test_support::DispatchPostgresTestDb::try_create(
            "adk_custody_scope",
            "fenced custody input notice selection",
        )
        .await
        .expect("custody selection contracts require real isolated PostgreSQL; never skip");
        let pool = db.connect_and_migrate().await;
        seed_input_episode(&env, T1);
        seed_input_episode(&env, T2);
        assert_eq!(boot_notice_pass(&env, &pool).await, 2);
        let unhinted = id_where(&pool, "target", &format!("channel:{T1}")).await;
        let hinted = id_where(&pool, "target", &format!("channel:{T2}")).await;
        // A conflicting agent channel mapping leaves the provider unknown.
        sqlx::query(
            "UPDATE message_outbox SET session_notice = jsonb_set(session_notice, '{provider_hint}', 'null')
              WHERE id = $1",
        )
        .bind(unhinted)
        .execute(&pool)
        .await
        .unwrap();
        let others = other_notices(&pool).await;
        let discord = ThreadDiscord::new(&[T1, T2], P, "p-fixture-cc").await;
        let parent_only = standby_allowing(P, &pool).await;
        let shared = Arc::new(pool.clone());
        drain_message_outbox_once(&shared, &parent_only, "custody-scope").await;
        let first_posts = discord.posts();
        let (sent, unhinted_failure) = (state(&pool, hinted).await, state(&pool, unhinted).await);
        let mut others_after = Vec::new();
        for id in others {
            others_after.push(state(&pool, id).await);
        }
        let channel = poise::serenity_prelude::ChannelId::new(T1);
        let relay = crate::services::discord::session_notice::provider_http(
            parent_only.as_ref(),
            &crate::services::provider::ProviderKind::Claude,
            channel,
        );
        let relay = relay.await.map(drop);
        sqlx::query("UPDATE message_outbox SET next_attempt_at = NULL WHERE id = $1")
            .bind(unhinted)
            .execute(&pool)
            .await
            .unwrap();
        let explicit = standby_allowing(T1, &pool).await;
        drain_message_outbox_once(&shared, &explicit, "custody-scope-explicit").await;
        let (all_posts, unhinted_after) = (discord.posts(), state(&pool, unhinted).await);
        drop(shared);
        pool.close().await;
        db.drop().await;

        assert_eq!(first_posts, [format!("/channels/{T2}/messages")], "4''-a");
        assert_eq!(sent.0, "sent", "4''-a");
        for (status, retries, error) in &others_after {
            assert_eq!((status.as_str(), *retries), ("pending", 1), "4''-c {error}");
            assert!(error.starts_with("503 "), "4''-c {error}");
        }
        let expected = format!("channel provider runtime unavailable or ambiguous: claude on {T1}");
        assert_eq!(relay, Err(expected), "4''-b");
        assert_eq!(
            (unhinted_failure.0.as_str(), unhinted_failure.1),
            ("pending", 1)
        );
        assert!(
            unhinted_failure.2.contains("found 0"),
            "4''-d {}",
            unhinted_failure.2
        );
        let second = [
            format!("/channels/{T2}/messages"),
            format!("/channels/{T1}/messages"),
        ];
        assert_eq!(all_posts, second, "4''-d explicit owner");
        assert_eq!(unhinted_after.0, "sent", "4''-d explicit owner");
    }
}
