//! Retention keeps the rows the resume and recovery readers still pick.
use crate::services::maintenance::jobs::db_retention::db_retention_job;
use sqlx::PgPool;

async fn exec(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("fixture `{sql}`: {err}"));
}

async fn keys(pool: &PgPool, sql: &'static str) -> Vec<String> {
    sqlx::query_scalar(sql)
        .fetch_all(pool)
        .await
        .unwrap_or_else(|err| panic!("read `{sql}`: {err}"))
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
        "INSERT INTO kanban_audit_logs (card_id, from_status, to_status, result, created_at) \
         VALUES ('k1', 'review', 'pending_decision', 'pd-old', NOW() - INTERVAL '200 days'), \
                ('k1', 'in_progress', 'pending_decision', 'pd-latest', NOW() - INTERVAL '190 days'), \
                ('k1', 'a', 'review', 'tie-small-id', NOW() - INTERVAL '185 days'), \
                ('k1', 'b', 'review', 'tie-large-id', NOW() - INTERVAL '185 days'), \
                (NULL, 'x', 'done', 'no-card', NOW() - INTERVAL '200 days'), \
                ('k2', 'old', 'done', 'k2-aged', NOW() - INTERVAL '200 days'), \
                ('k2', 'null', 'done', 'k2-null-time', NULL), \
                ('k3', 'c', 'pending_decision', 'in-window', NOW() - INTERVAL '170 days'); \
         INSERT INTO review_tuning_outcomes \
             (card_id, review_round, verdict, outcome, created_at) \
         VALUES ('t1', 1, 'tn-r1', 'true_negative', NOW() - INTERVAL '100 days'), \
                ('t1', 2, 'tn-r2a', 'true_negative', NOW() - INTERVAL '100 days'), \
                ('t1', 2, 'tn-r2b', 'true_negative', NOW() - INTERVAL '100 days'), \
                ('t1', NULL, 'tn-no-round', 'true_negative', NOW() - INTERVAL '100 days'), \
                ('t1', 1, 'fn-old', 'false_negative', NOW() - INTERVAL '100 days'), \
                ('t1', 1, 'fn-new', 'false_negative', NOW() - INTERVAL '95 days'), \
                ('t1', 1, 'tp-aged', 'true_positive', NOW() - INTERVAL '100 days'), \
                (NULL, 3, 'no-card', 'true_negative', NOW() - INTERVAL '100 days'), \
                ('t1', 3, 'recent', 'true_positive', NOW() - INTERVAL '10 days'); \
         INSERT INTO agent_recovery_channel_state \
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
    for (table, deleted) in [
        ("kanban_audit_logs", 3),
        ("review_tuning_outcomes", 4),
        ("agent_recovery_checkpoint_events", 3),
    ] {
        assert_eq!(
            live.get(table, "delete").map(|t| t.rows_affected),
            Some(deleted),
            "{table}: rows no reader picks are deleted"
        );
    }
    assert_eq!(
        readers(pool.clone()).await,
        before,
        "the readers answer as before"
    );
    assert_eq!(
        keys(&pool, "SELECT result FROM kanban_audit_logs ORDER BY 1").await,
        [
            "in-window",
            "k2-aged",
            "k2-null-time",
            "pd-latest",
            "tie-large-id"
        ]
        .map(String::from)
    );
    assert_eq!(
        keys(
            &pool,
            "SELECT verdict FROM review_tuning_outcomes ORDER BY 1"
        )
        .await,
        ["fn-new", "recent", "tn-r1", "tn-r2a", "tn-r2b"].map(String::from)
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_keeps_the_newest_campaign_rows_and_the_whole_current_run_pg() {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_db_retention_campaign",
        "campaign history retention",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    exec(&pool, "
        INSERT INTO server_campaign_keys VALUES ('campaign'), ('campaign-2');
        INSERT INTO server_campaign_runs (campaign_id, run_id, document, nodes, definition_pin)
            SELECT campaign_id, r, '{}', '{}', '{}' FROM server_campaign_keys
            CROSS JOIN (VALUES ('run'), ('old-run')) AS runs(r);
        INSERT INTO server_campaign_definitions
            (campaign_id, revision, definition, control, run_id, nodes, event_sequence, last_event_at)
            SELECT campaign_id, 1, '{}', '{}', 'run', '{}', 1, now() FROM server_campaign_keys;
        INSERT INTO server_campaign_actions (campaign_id, run_id, action_id, document)
            SELECT campaign_id, run_id, a, '{}' FROM server_campaign_runs
            CROSS JOIN (VALUES ('action'), ('action-b')) AS actions(a);
        INSERT INTO server_campaign_events (campaign_id, run_id, sequence, document)
            SELECT 'campaign', 'old-run', g, '{}'::jsonb FROM generate_series(100, 5104) g
            UNION ALL SELECT 'campaign', 'run', g, '{}' FROM generate_series(10, 12) g
            UNION ALL SELECT 'campaign-2', 'old-run', g, '{}' FROM generate_series(10, 12) g;
        INSERT INTO server_campaign_run_history (campaign_id, run_id, sequence, document, nodes, definition_pin)
            SELECT campaign_id, run_id, sequence, document, '{}', '{}' FROM server_campaign_events;
        INSERT INTO server_campaign_action_history (campaign_id, run_id, action_id, sequence, document)
            SELECT campaign_id, run_id, 'action', sequence, document FROM server_campaign_events;
        INSERT INTO server_campaign_action_history (campaign_id, run_id, action_id, sequence, document)
            SELECT 'campaign', 'old-run', 'action-b', g, '{}' FROM generate_series(104, 105) g;
        INSERT INTO server_campaign_events (campaign_id, run_id, sequence, document)
            VALUES ('campaign', NULL, 20, '{}');
    ").await;
    let snapshot = |pool: PgPool, campaign: &'static str| async move {
        sqlx::query_as::<_, (String, Option<String>, i64)>("
            SELECT 'event' AS kind, run_id, sequence FROM server_campaign_events WHERE campaign_id = $1
            UNION ALL SELECT 'run', run_id, sequence FROM server_campaign_run_history WHERE campaign_id = $1
            UNION ALL SELECT action_id, run_id, sequence FROM server_campaign_action_history WHERE campaign_id = $1
            ORDER BY 1, 2, 3
        ").bind(campaign).fetch_all(&pool).await.unwrap()
    };
    let before = snapshot(pool.clone(), "campaign").await;
    let second = snapshot(pool.clone(), "campaign-2").await;
    let counts = |report: &crate::services::maintenance::jobs::db_retention::RetentionReport,
                  action: &str| {
        [
            "server_campaign_events",
            "server_campaign_run_history",
            "server_campaign_action_history",
        ]
        .map(|table| report.get(table, action).unwrap().rows_affected)
    };
    assert_eq!(second.len(), 9);
    let dry = db_retention_job(&pool, true).await.unwrap();
    assert_eq!(counts(&dry, "delete_would"), [6, 5, 7]);
    assert_eq!(snapshot(pool.clone(), "campaign").await, before);
    let live = db_retention_job(&pool, false).await.unwrap();
    assert_eq!(counts(&live, "delete"), [6, 5, 7]);
    let kept: Vec<_> = before
        .into_iter()
        .filter(|(kind, run, seq)| {
            run.as_deref() == Some("run") || (*seq >= 105 && !(kind == "action" && *seq == 105))
        })
        .collect();
    assert_eq!(snapshot(pool.clone(), "campaign").await, kept);
    assert_eq!(snapshot(pool.clone(), "campaign-2").await, second);
    exec(
        &pool,
        "UPDATE server_campaign_definitions SET run_id = 'old-run' WHERE campaign_id = 'campaign'",
    )
    .await;
    let next = db_retention_job(&pool, false).await.unwrap();
    assert_eq!(counts(&next, "delete"), [3, 3, 3]);
    assert!(
        snapshot(pool.clone(), "campaign")
            .await
            .iter()
            .all(|(_, run, _)| run.as_deref() == Some("old-run"))
    );
    assert_eq!(snapshot(pool.clone(), "campaign-2").await, second);
    pool.close().await;
    db.drop().await;
}
