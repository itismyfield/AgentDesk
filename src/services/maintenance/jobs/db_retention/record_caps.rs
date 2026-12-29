use super::*;

const STAT_DATE: &str = "stat_date < to_char(CURRENT_DATE - $1::INT, 'YYYY-MM-DD')";

const CHECKPOINT_EVENT: &str = "at < NOW() - ($1::INT || ' days')::INTERVAL \
     AND id NOT IN (SELECT id FROM (SELECT id, \
             ROW_NUMBER() OVER (PARTITION BY channel_id ORDER BY seq DESC) AS newest \
         FROM agent_recovery_checkpoint_events) ranked WHERE newest <= 8)";

const API_FRICTION_ISSUE: &str = "COALESCE(last_event_at, updated_at, created_at) \
         < NOW() - ($1::INT || ' days')::INTERVAL \
     AND NOT EXISTS (SELECT 1 FROM api_friction_events e \
         WHERE e.fingerprint = api_friction_issues.fingerprint)";

const CAPS: [(&str, &str, i32); 8] = [
    (
        "audit_logs",
        "timestamp < NOW() - ($1::INT || ' days')::INTERVAL",
        AUDIT_RECORD_RETENTION_DAYS,
    ),
    (
        "recovery_audit_records",
        CREATED_AT,
        AUDIT_RECORD_RETENTION_DAYS,
    ),
    (
        "session_termination_events",
        CREATED_AT,
        AUDIT_RECORD_RETENTION_DAYS,
    ),
    ("slo_aggregates", CREATED_AT, SLO_AGGREGATES_RETENTION_DAYS),
    (
        "api_friction_events",
        CREATED_AT,
        API_FRICTION_EVENT_RETENTION_DAYS,
    ),
    (
        "memento_feedback_turn_stats",
        STAT_DATE,
        MEMENTO_FEEDBACK_STATS_RETENTION_DAYS,
    ),
    (
        "agent_recovery_checkpoint_events",
        CHECKPOINT_EVENT,
        CHECKPOINT_EVENT_RETENTION_DAYS,
    ),
    (
        "api_friction_issues",
        API_FRICTION_ISSUE,
        API_FRICTION_ISSUE_RETENTION_DAYS,
    ),
];

pub(super) async fn retain(pool: &PgPool, report: &mut RetentionReport) -> Result<()> {
    let expired = crate::db::session_transcripts::expire_archive(pool).await?;
    report.record("session_transcripts_archive", "delete", expired);
    let expired = crate::db::turns::expire_archive(pool).await?;
    report.record("turns_archive", "delete", expired);
    for (table, aged, days) in CAPS {
        retain_table_by_where(pool, report, table, aged, days).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn ids(pool: &PgPool, sql: String) -> Vec<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
            .fetch_all(pool)
            .await
            .unwrap_or_else(|err| panic!("read survivors `{sql}`: {err}"))
    }

    const AGE: &str = "NOW() - ($2::INT || ' days')::INTERVAL";
    fn capped_tables() -> Vec<(&'static str, &'static str, String, i32)> {
        vec![
            (
                "slo_aggregates",
                "metric",
                format!(
                    "INSERT INTO slo_aggregates \
                     (window_start_ms, window_end_ms, metric, value, created_at) \
                     VALUES (0, 1, $1, 1.0, {AGE})"
                ),
                90,
            ),
            (
                "audit_logs",
                "entity_id",
                format!(
                    "INSERT INTO audit_logs (entity_type, entity_id, action, timestamp) \
                     VALUES ('kanban_card', $1, 'update', {AGE})"
                ),
                180,
            ),
            (
                "recovery_audit_records",
                "channel_id",
                format!(
                    "INSERT INTO recovery_audit_records (channel_id, source, message_count, \
                     max_chars_per_message, redacted_preview, content_sha256, created_at) \
                     VALUES ($1, 'test', 1, 1, '', '', {AGE})"
                ),
                180,
            ),
            (
                "session_termination_events",
                "session_key",
                format!(
                    "INSERT INTO session_termination_events \
                     (session_key, killer_component, reason_code, created_at) \
                     VALUES ($1, 'test', 'test', {AGE})"
                ),
                180,
            ),
            (
                "api_friction_events",
                "fingerprint",
                format!(
                    "INSERT INTO api_friction_events \
                     (id, fingerprint, endpoint, friction_type, summary, payload_json, created_at) \
                     VALUES ($1, $1, '/x', 'test', 'test', '{{}}'::jsonb, {AGE})"
                ),
                90,
            ),
            (
                "memento_feedback_turn_stats",
                "turn_id",
                "INSERT INTO memento_feedback_turn_stats (turn_id, stat_date, agent_id, provider) \
                 VALUES ($1, to_char(CURRENT_DATE - $2::INT, 'YYYY-MM-DD'), 'agent', 'codex')"
                    .to_string(),
                90,
            ),
            (
                "turns_archive",
                "turn_id",
                format!(
                    "INSERT INTO turns_archive (turn_id, channel_id, started_at, finished_at) \
                     VALUES ($1, 'chan', {AGE}, {AGE})"
                ),
                365,
            ),
        ]
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_retention_caps_record_tables_to_their_windows() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_record_caps",
            "db_retention record table caps",
        )
        .await;
        let pool = db.connect_and_migrate().await;

        let tables = capped_tables();
        for (table, _, insert, days) in &tables {
            for (key, age) in [("old", days + 1), ("new", days - 1)] {
                sqlx::query(sqlx::AssertSqlSafe(insert.clone()))
                    .bind(key)
                    .bind(age)
                    .execute(&pool)
                    .await
                    .unwrap_or_else(|err| panic!("seed {table} {key}: {err}"));
            }
        }
        for (id, key, age) in [(1_000_001_i64, "old", 181), (1_000_002, "new", 179)] {
            sqlx::query(
                "INSERT INTO session_transcripts_archive (id, turn_id, created_at) \
                 VALUES ($3, $1, NOW() - ($2::INT || ' days')::INTERVAL)",
            )
            .bind(key)
            .bind(age)
            .bind(id)
            .execute(&pool)
            .await
            .expect("seed archive row");
        }
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, created_at) \
             VALUES ('hot-100', NOW() - INTERVAL '100 days')",
        )
        .execute(&pool)
        .await
        .expect("seed hot transcript");

        let mut keyed: Vec<(&'static str, &'static str)> =
            tables.iter().map(|t| (t.0, t.1)).collect();
        keyed.push(("session_transcripts_archive", "turn_id"));
        let survivors = |pool: PgPool, keyed: Vec<(&'static str, &'static str)>| async move {
            let mut all = Vec::new();
            for (table, key) in keyed {
                let rows = ids(&pool, format!("SELECT {key} FROM {table} ORDER BY 1")).await;
                all.push((table, rows));
            }
            all
        };
        let report = db_retention_job(&pool).await.expect("live pass");
        for (table, _) in &keyed {
            assert_eq!(
                report.get(table, "delete").map(|t| t.rows_affected),
                Some(1),
                "{table}: live pass deletes the one aged row"
            );
        }
        for (table, rows) in survivors(pool.clone(), keyed.clone()).await {
            let expected = if table == "session_transcripts_archive" {
                vec!["hot-100", "new"]
            } else {
                vec!["new"]
            };
            assert_eq!(
                rows, expected,
                "{table}: only the row past the window is deleted"
            );
        }

        pool.close().await;
        db.drop().await;
    }
}
