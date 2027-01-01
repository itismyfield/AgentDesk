use super::*;
use crate::db::relay_dead_letter::{self as dlq, RelayDeadLetterRecord};

#[tokio::test(flavor = "current_thread")]
async fn i7441_failed_dlq_preserves_frontier_and_retry() {
    let root = scoped_runtime_root();
    let shared = super::super::super::discord_fixture::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(7_441_004);
    #[cfg(unix)]
    let _ready = crate::services::chat::catch_up::fixtures::ready_for_recovery_tests(channel);
    let old = message_id_with_age(4, Duration::from_secs(86_401));
    let fresh = message_id_with_age(5, Duration::from_secs(30));
    write_checkpoint(root.path(), &provider, channel, old.get() - 1);
    shared.settings.write().await.owner_user_id = Some(HUMAN_ID);
    let mut api = TestCatchUpApi::new(vec![
        discord_message(channel, old, HUMAN_ID, false, "unpreserved"),
        discord_message(channel, fresh, HUMAN_ID, false, "later input"),
    ]);
    api.fail_dead_letter = true;
    run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
    assert_eq!(
        super::super::scan_progress::read(channel),
        Some(old.get() - 1)
    );
    assert!(
        shared
            .catch_up_retry_pending
            .get(&channel)
            .unwrap()
            .checkpoint
            < old.get()
    );
    assert!(
        crate::services::chat::catch_up::fixtures::queued_items_for_tests(&shared, channel)
            .await
            .is_empty()
    );
}

fn record(channel: u64, message: u64) -> RelayDeadLetterRecord {
    RelayDeadLetterRecord {
        kind: dlq::KIND_CATCH_UP_TOO_OLD.into(),
        channel_id: channel.to_string(),
        author_id: Some(HUMAN_ID.to_string()),
        message_id: Some(message.to_string()),
        content: "unanswered input".into(),
        reason: "age_secs=400 > max_age_secs=300".into(),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_awaited_too_old_existing_prunes_retention_pg() {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "i7441_retention",
        "awaited retention",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let row = record(7441, 1);
    dlq::insert(&pool, &row).await.unwrap();
    let mut old = row.clone();
    old.kind = dlq::KIND_QUEUE_OVERFLOW.into();
    dlq::insert(&pool, &old).await.unwrap();
    sqlx::query("UPDATE relay_dead_letter SET created_at=NOW()-INTERVAL '31 days' WHERE kind=$1")
        .bind(dlq::KIND_QUEUE_OVERFLOW)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        dlq::record_too_old(Some(&pool), row.clone()).await,
        Some(dlq::TooOldRecordOutcome::Existing)
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM relay_dead_letter WHERE kind=$1")
                    .bind(dlq::KIND_QUEUE_OVERFLOW)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            if count == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("awaited duplicate recording must still run retention");
    pool.close().await;
    db.drop().await;
}
