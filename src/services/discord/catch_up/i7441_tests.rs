use super::*;
use crate::db::relay_dead_letter::{self as dlq, RelayDeadLetterRecord};
use crate::services::discord::outbound::completed_turn_ledger;

pub(in crate::services::discord) async fn assert_aged_delivery_settled(
    root: &std::path::Path,
    shared: &Arc<super::super::SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    message: MessageId,
) {
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    write_checkpoint(root, provider, channel, message.get() - 1);
    let api = TestCatchUpApi::new(vec![discord_message(
        channel,
        message,
        HUMAN_ID,
        false,
        "already answered input",
    )]);
    run_catch_up_sweep(CatchUpDeps::new(&api, shared, provider)).await;
    assert!(
        api.dead_letters.lock().unwrap().is_empty(),
        "answered input became TooOld"
    );
    assert!(
        super::super::super::mailbox_snapshot(shared, channel)
            .await
            .intervention_queue
            .is_empty()
    );
    let settled = completed_turn_ledger::settled_user_msg_ids(provider, channel.get());
    assert!(
        settled.contains(&message.get()),
        "actual delivery must produce settlement evidence"
    );
    let mut input = view(HUMAN_ID, false, 400, "already answered input");
    input.message_id = message.get();
    assert_eq!(
        classify_catch_up_message(
            &input,
            Some(CURRENT_BOT_ID),
            &HashSet::new(),
            &settled,
            300,
            &[],
            None,
            None
        ),
        CatchUpClassification::Settled
    );
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_repeated_too_old_sweep_one_row_pg() {
    let root = scoped_runtime_root();
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
        "i7441_repeat",
        "repeat TooOld",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let shared = super::super::super::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(7_441_001);
    let message = message_id_with_age(1, Duration::from_secs(400));
    write_checkpoint(root.path(), &provider, channel, message.get() - 1);
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(HUMAN_ID);
    }
    for _ in 0..2 {
        let api = TestCatchUpApi::new(vec![discord_message(
            channel,
            message,
            HUMAN_ID,
            false,
            "unanswered input",
        )]);
        run_catch_up_sweep(CatchUpDeps::new(&api, &shared, &provider)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM relay_dead_letter WHERE kind=$1 AND channel_id=$2 AND message_id=$3",
    )
    .bind(dlq::KIND_CATCH_UP_TOO_OLD)
    .bind(channel.to_string())
    .bind(message.to_string())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1, "one input must have one durable loss record");
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn i7441_failed_dlq_preserves_frontier_and_retry() {
    let root = scoped_runtime_root();
    let shared = super::super::super::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(7_441_004);
    let old = message_id_with_age(4, Duration::from_secs(400));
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
        super::super::scan_progress::read(&provider, channel),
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
        super::super::super::mailbox_snapshot(&shared, channel)
            .await
            .intervention_queue
            .is_empty()
    );
}

#[cfg(unix)]
pub(in crate::services::discord) async fn assert_aged_o_unsettled(
    root: &std::path::Path,
    shared: &Arc<super::super::SharedData>,
    channel: ChannelId,
    input: MessageId,
) {
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(OWNER_ID);
        settings.allow_all_users = true;
    }
    write_checkpoint(root, &ProviderKind::Claude, channel, input.get() - 1);
    let api = TestCatchUpApi::new(vec![discord_message(
        channel,
        input,
        HUMAN_ID,
        false,
        "unproven input",
    )]);
    run_catch_up_sweep(CatchUpDeps::new(&api, shared, &ProviderKind::Claude)).await;
    assert!(
        !api.dead_letters.lock().unwrap().is_empty(),
        "unproven aged input remains TooOld"
    );
    assert!(
        !completed_turn_ledger::settled_user_msg_ids(&ProviderKind::Claude, channel.get())
            .contains(&input.get())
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
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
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
