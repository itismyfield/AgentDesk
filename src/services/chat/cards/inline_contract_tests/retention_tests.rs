use super::*;

#[tokio::test]
async fn monitor_receipt_retention_is_bounded_and_outlives_card_retention_pg() {
    let (database, pool) = database("bounded Monitor receipt retention").await;
    sqlx::query(
        "INSERT INTO task_notification_monitor_receipt
         (channel_id,provider,session_key,event_key,payload_fingerprint,discord_message_id,bot_key,observed_at)
         SELECT $1,'claude','retention','old',md5('old:' || n::text),$2,'provider:claude',
                NOW() - INTERVAL '29 days' FROM generate_series(1,80) AS n",
    )
    .bind(CHANNEL as i64)
    .bind(LEGACY_MESSAGE as i64)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO task_notification_monitor_receipt
         (channel_id,provider,session_key,event_key,payload_fingerprint,discord_message_id,bot_key,observed_at)
         VALUES ($1,'claude','retention','recent',md5('recent'),$2,'provider:claude',NOW()),
                ($1,'claude','retention','past-card-gc',md5('past-card-gc'),$2,'provider:claude',
                 NOW() - INTERVAL '8 days')",
    )
    .bind(CHANNEL as i64)
    .bind(LEGACY_MESSAGE as i64)
    .execute(&pool)
    .await
    .unwrap();
    store::tests::cleanup_old_rows_pg_checked(&pool)
        .await
        .unwrap();
    let old: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_notification_monitor_receipt WHERE event_key='old'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        old, 16,
        "one cleanup deletes only the existing 64-row batch"
    );
    let retained: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_notification_monitor_receipt WHERE event_key <> 'old'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        retained, 2,
        "recent receipts outlive the seven-day card GC window"
    );
    store::tests::cleanup_old_rows_pg_checked(&pool)
        .await
        .unwrap();
    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM task_notification_monitor_receipt")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        remaining, 2,
        "expired receipts are eventually removed; recent receipts survive"
    );
    pool.close().await;
    database.drop().await;
}
