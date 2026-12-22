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

async fn processing_row(pool: &PgPool, owner: &str) -> (i64, chrono::DateTime<chrono::Utc>) {
    let id = sqlx::query_scalar(
        "INSERT INTO message_outbox(target,content,bot,source,status)
         VALUES('channel:900','body','notify','system','pending') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    (id, claim_as(pool, id, owner).await)
}

#[tokio::test]
async fn fence_stale_lease_is_noop_pg() {
    let Some((db, pool)) = setup("fence_stale_lease").await else {
        return;
    };
    let (id, stale_claimed_at) = processing_row(&pool, "w1").await;
    let fresh_claimed_at = claim_as(&pool, id, "w2").await;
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
async fn fence_live_lease_clears_and_stamps_pg() {
    let Some((db, pool)) = setup("fence_live_lease").await else {
        return;
    };
    let (id, claimed_at) = processing_row(&pool, "w1").await;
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
