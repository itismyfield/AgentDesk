use super::message_outbox_circuit_authority::*;
use sqlx::{PgPool, Row};

async fn setup(
    name: &str,
) -> Option<(crate::db::dispatch_test_db::DispatchPostgresTestDb, PgPool)> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(name, name).await?;
    let pool = db.connect_and_migrate().await;
    Some((db, pool))
}

async fn claim_as(pool: &PgPool, id: i64, owner: &str) -> chrono::DateTime<chrono::Utc> {
    sqlx::query_scalar(
        "UPDATE message_outbox SET status='processing', claim_owner=$2, claimed_at=NOW()
          WHERE id=$1 RETURNING claimed_at",
    )
    .bind(id)
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn processing_circuit_row(
    pool: &PgPool,
    channel: &str,
    owner: &str,
) -> (i64, chrono::DateTime<chrono::Utc>) {
    sqlx::query(
        "INSERT INTO message_outbox_circuit_authority
             (provider,channel_id,owner_instance_id,owner_generation,episode_key,
              baseline_relay_offset,open_generation,authority_epoch)
         VALUES ('discord',$1,'node-a',7,'e1',10,1,1)",
    )
    .bind(channel)
    .execute(pool)
    .await
    .unwrap();
    let target = format!("channel:{channel}");
    let dedupe_key = format!("circuit-fence-{channel}");
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO message_outbox
             (target,content,bot,source,status,reason_code,session_key,dedupe_key,dedupe_expires_at,
              circuit_provider,circuit_channel_id,circuit_episode_key,circuit_baseline_relay_offset,
              circuit_open_generation,circuit_authority_epoch,circuit_dedupe_ttl_secs,
              circuit_owner_instance_id,circuit_owner_generation)
         VALUES ($1,'body','notify','system','pending','fence',$1,$2,NOW()+INTERVAL '300 seconds',
                 'discord',$3,'e1',10,1,1,300,'node-a',7)
         RETURNING id",
    )
    .bind(&target)
    .bind(&dedupe_key)
    .bind(channel)
    .fetch_one(pool)
    .await
    .unwrap();
    let claimed_at = claim_as(pool, id, owner).await;
    (id, claimed_at)
}

#[tokio::test]
async fn fence_revoked_authority_cancels_processing_row_pg() {
    let Some((db, pool)) = setup("fence_revoked_authority").await else {
        return;
    };
    let (id, claimed_at) = processing_circuit_row(&pool, "601", "w1").await;
    sqlx::query(
        "UPDATE message_outbox_circuit_authority SET revoked_at=NOW()
          WHERE provider='discord' AND channel_id='601'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        fence_claimed_delivery(&pool, id, "w1", claimed_at)
            .await
            .unwrap(),
        DeliveryFenceOutcome::Fenced
    );
    let row = sqlx::query(
        "SELECT status,cancel_reason,dedupe_key,cancelled_at,delivery_fence_checked_at
           FROM message_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "cancelled");
    assert_eq!(
        row.get::<Option<String>, _>("cancel_reason").as_deref(),
        Some(DELIVERY_FENCE_CANCEL_REASON)
    );
    assert!(row.get::<Option<String>, _>("dedupe_key").is_none());
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("cancelled_at")
            .is_some()
    );
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("delivery_fence_checked_at")
            .is_some(),
        "fenced row must stamp delivery_fence_checked_at"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn fence_superseded_epoch_cancels_processing_row_pg() {
    let Some((db, pool)) = setup("fence_superseded_epoch").await else {
        return;
    };
    let (id, claimed_at) = processing_circuit_row(&pool, "602", "w1").await;
    sqlx::query(
        "UPDATE message_outbox_circuit_authority SET episode_key='e2', authority_epoch=2
          WHERE provider='discord' AND channel_id='602'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        fence_claimed_delivery(&pool, id, "w1", claimed_at)
            .await
            .unwrap(),
        DeliveryFenceOutcome::Fenced
    );
    let status: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn fence_live_authority_clears_and_stamps_pg() {
    let Some((db, pool)) = setup("fence_live_authority").await else {
        return;
    };
    let (id, claimed_at) = processing_circuit_row(&pool, "603", "w1").await;
    assert_eq!(
        fence_claimed_delivery(&pool, id, "w1", claimed_at)
            .await
            .unwrap(),
        DeliveryFenceOutcome::Cleared
    );
    let row = sqlx::query(
        "SELECT status,claim_owner,delivery_fence_checked_at FROM message_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row.get::<String, _>("status"),
        "processing",
        "a live row keeps its lease and proceeds to delivery"
    );
    assert_eq!(
        row.get::<Option<String>, _>("claim_owner").as_deref(),
        Some("w1")
    );
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("delivery_fence_checked_at")
            .is_some(),
        "a cleared row still stamps delivery_fence_checked_at"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn fence_stale_lease_is_noop_pg() {
    let Some((db, pool)) = setup("fence_stale_lease").await else {
        return;
    };
    let (id, stale_claimed_at) = processing_circuit_row(&pool, "604", "w1").await;
    let fresh_claimed_at = claim_as(&pool, id, "w2").await;
    sqlx::query(
        "UPDATE message_outbox_circuit_authority SET revoked_at=NOW()
          WHERE provider='discord' AND channel_id='604'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        fence_claimed_delivery(&pool, id, "w1", stale_claimed_at)
            .await
            .unwrap(),
        DeliveryFenceOutcome::LeaseLost
    );
    let row = sqlx::query(
        "SELECT status,claim_owner,claimed_at,delivery_fence_checked_at
           FROM message_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("status"), "processing");
    assert_eq!(
        row.get::<Option<String>, _>("claim_owner").as_deref(),
        Some("w2")
    );
    assert_eq!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("claimed_at"),
        Some(fresh_claimed_at)
    );
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("delivery_fence_checked_at")
            .is_none(),
        "a stale worker must not stamp or mutate the row"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn fence_non_circuit_row_clears_pg() {
    let Some((db, pool)) = setup("fence_non_circuit").await else {
        return;
    };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO message_outbox(target,content,bot,source,status)
         VALUES('channel:900','body','notify','system','pending') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let claimed_at = claim_as(&pool, id, "w1").await;
    assert_eq!(
        fence_claimed_delivery(&pool, id, "w1", claimed_at)
            .await
            .unwrap(),
        DeliveryFenceOutcome::Cleared
    );
    let row =
        sqlx::query("SELECT status,delivery_fence_checked_at FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row.get::<String, _>("status"), "processing");
    assert!(
        row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("delivery_fence_checked_at")
            .is_some()
    );
    pool.close().await;
    db.drop().await;
}
