//! Retention keeps the rows the resume and recovery readers still pick.
use crate::services::maintenance::jobs::db_retention::db_retention_job;
use sqlx::PgPool;

async fn exec(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("fixture `{sql}`: {err}"));
}

/// Audit, tuning and checkpoint rows go only when no reader can pick them; the resume and
/// recovery readers answer as before (the reopen reader is checked in `tuning_aggregate`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_retention_keeps_rows_the_resume_and_recovery_readers_use() {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_db_retention_record_caps_r2c",
        "db_retention audit tuning checkpoint rows",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    // Labels ride in `result`, `verdict` and `writer_agent_id`. Rows of one statement
    // share `NOW()`, so equal ages tie exactly.
    exec(
        &pool,
        "INSERT INTO agent_recovery_channel_state \
             (channel_id, status, owner_agent_id, fallback_agent_id, active_writer_agent_id) \
         VALUES ('c1', 'owner', 'a', 'b', 'a'), ('c2', 'owner', 'a', 'b', 'a'); \
         INSERT INTO agent_recovery_checkpoint_events \
             (id, channel_id, seq, at, writer_agent_id, kind, payload, payload_bytes) \
         SELECT channel || '-' || seq, channel, seq, \
                NOW() - CASE WHEN seq = 11 THEN INTERVAL '10 days' ELSE INTERVAL '100 days' END, \
                channel || '-' || seq, 'owner_progress', \
                '{\"schema_version\":1,\"identity_label\":\"t\",\"goal\":\"\",\"progress\":\"\", \
                  \"decisions\":\"\",\"files\":[],\"next\":\"\",\"last_user_message\":\"\"}'::jsonb, 0 \
         FROM (SELECT 'c1' AS channel, generate_series(1, 11) AS seq \
               UNION ALL SELECT 'c2', generate_series(1, 3)) s",
    )
    .await;

    let readers = |pool: PgPool| async move {
        let mut events = Vec::new();
        for channel in ["c1", "c2"] {
            let loaded = crate::services::agent_recovery::checkpoint::load_checkpoint_events(
                &pool,
                channel,
                crate::services::agent_recovery::checkpoint::DEFAULT_READ_EVENT_LIMIT as i64,
            )
            .await
            .expect("checkpoint events");
            events.push(loaded.into_iter().map(|e| e.id).collect::<Vec<_>>());
        }
        events
    };
    let before = readers(pool.clone()).await;

    let live = db_retention_job(&pool, false).await.expect("live pass");
    assert_eq!(
        live.get("agent_recovery_checkpoint_events", "delete")
            .map(|t| t.rows_affected),
        Some(3)
    );
    assert_eq!(
        readers(pool.clone()).await,
        before,
        "the readers answer as before"
    );
    pool.close().await;
    db.drop().await;
}
