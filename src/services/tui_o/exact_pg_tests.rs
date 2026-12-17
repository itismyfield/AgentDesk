#[cfg(unix)]
#[tokio::test]
async fn exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt() {
    crate::services::discord::exact_duplicate_pg_full_fields_and_legacy_same_key_other_attempt()
        .await;
}

#[cfg(unix)]
#[tokio::test]
async fn exact_ack_pg_waits_for_commit_barrier() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::tui_o::exact_episode::EpisodeEvidence;
    use crate::services::tui_o::exact_pg::record_episode_evidence;
    use crate::services::tui_o::exact_submission::{COMMIT_BARRIER, CommitBarrier};
    use uuid::Uuid;

    crate::services::discord::health::test_support::install_runtime_ports_for_tests();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut record = crate::services::tui_o::exact_episode::tests::fixture().remove(0);
    record.episode = Uuid::new_v4();
    if let EpisodeEvidence::Pin(pin) = &mut record.evidence {
        pin.episode = record.episode;
    }
    let (entered, reached) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    *COMMIT_BARRIER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(CommitBarrier {
        episode: record.episode,
        entered,
        release: released,
    });
    let p = pool.clone();
    let copy = record.clone();
    let mut task = tokio::spawn(async move { record_episode_evidence(true, &p, &copy).await });
    let pid = tokio::time::timeout(std::time::Duration::from_secs(10), reached)
        .await
        .expect("writer reached barrier")
        .unwrap();
    let matching: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND pid=$1 AND state='idle in transaction'")
        .bind(pid).fetch_one(&pool).await.unwrap();
    assert_eq!(
        matching, 1,
        "target database/PID reached pre-COMMIT barrier"
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM public.delivery_journal_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "INSERT is not visible before COMMIT");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), &mut task)
            .await
            .is_err(),
        "ACK before commit"
    );
    release.send(()).unwrap();
    let ack = task.await.unwrap().unwrap().expect("commit ack");
    assert_eq!(
        record_episode_evidence(true, &pool, &record).await.unwrap(),
        Some(ack)
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM public.delivery_journal_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}
