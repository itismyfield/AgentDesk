mod record_caps;
use crate::db::session_transcripts::TRANSCRIPT_RETENTION_DAYS;
use anyhow::Result;
use sqlx::{PgPool, postgres::PgQueryResult};

#[derive(Debug, Clone)]
pub struct TableReport {
    pub table_name: &'static str,
    pub action: &'static str,
    pub rows_affected: i64,
}

#[derive(Debug, Clone, Default)]
pub struct RetentionReport {
    pub tables: Vec<TableReport>,
}

impl RetentionReport {
    fn record(&mut self, table_name: &'static str, action: &'static str, done: PgQueryResult) {
        self.tables.push(TableReport {
            table_name,
            action,
            rows_affected: done.rows_affected() as i64,
        });
    }

    pub fn summary(&self) -> Vec<String> {
        self.tables
            .iter()
            .map(|t| format!("{}:{}={}", t.table_name, t.action, t.rows_affected))
            .collect()
    }

    pub fn total_deleted(&self) -> i64 {
        self.tables
            .iter()
            .filter(|t| t.action == "delete")
            .map(|t| t.rows_affected)
            .sum()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn get(&self, table: &str, action: &str) -> Option<&TableReport> {
        self.tables
            .iter()
            .find(|t| t.table_name == table && t.action == action)
    }
}

const TURN_LIFECYCLE_RETENTION_DAYS: i32 = 30;
const SKILL_USAGE_RETENTION_DAYS: i32 = 90;
const TURNS_RETENTION_DAYS: i32 = 90;
const TRANSCRIPT_ARCHIVE_RETENTION_DAYS: i32 = TRANSCRIPT_RETENTION_DAYS + 90;
const SLO_AGGREGATES_RETENTION_DAYS: i32 = 90;
const AUDIT_RECORD_RETENTION_DAYS: i32 = 180;
const API_FRICTION_EVENT_RETENTION_DAYS: i32 = 90;
const MEMENTO_FEEDBACK_STATS_RETENTION_DAYS: i32 = 90;
const CHECKPOINT_EVENT_RETENTION_DAYS: i32 = 90;
const API_FRICTION_ISSUE_RETENTION_DAYS: i32 = 365;
const TURNS_ARCHIVE_RETENTION_DAYS: i32 = 365;
const CREATED_AT: &str = "created_at < NOW() - ($1::INT || ' days')::INTERVAL";
const WINDOWS: [(&str, &str, i32); 2] = [
    (
        "turn_lifecycle_events",
        CREATED_AT,
        TURN_LIFECYCLE_RETENTION_DAYS,
    ),
    (
        "skill_usage",
        "used_at IS NOT NULL AND used_at < NOW() - ($1::INT || ' days')::INTERVAL",
        SKILL_USAGE_RETENTION_DAYS,
    ),
];

pub async fn db_retention_job(pool: &PgPool) -> Result<RetentionReport> {
    db_retention_pass(pool, || crate::db::postgres::background_should_yield(pool)).await
}

async fn db_retention_pass(
    pool: &PgPool,
    should_yield: impl Fn() -> bool,
) -> Result<RetentionReport> {
    let mut report = RetentionReport::default();

    yield_to_foreground(&should_yield).await;
    retain_session_transcripts(pool, &mut report).await?;
    yield_to_foreground(&should_yield).await;
    let sent = crate::db::message_outbox::delete_sent(pool).await?;
    report.record("message_outbox", "delete", sent);
    for (table, aged, days) in WINDOWS {
        yield_to_foreground(&should_yield).await;
        retain_table_by_where(pool, &mut report, table, aged, days).await?;
    }
    yield_to_foreground(&should_yield).await;
    retain_turns(pool, &mut report).await?;
    yield_to_foreground(&should_yield).await;
    record_caps::retain(pool, &mut report).await?;
    yield_to_foreground(&should_yield).await;

    tracing::info!(
        total_deleted = report.total_deleted(),
        table_count = report.tables.len(),
        "[db_retention] pass complete"
    );
    Ok(report)
}

async fn yield_to_foreground(should_yield: &impl Fn() -> bool) {
    for _ in 0..30 {
        if !should_yield() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

async fn retain_session_transcripts(pool: &PgPool, report: &mut RetentionReport) -> Result<()> {
    let mut tx = pool.begin().await?;
    let archived = sqlx::query(
        "INSERT INTO archived_transcript_bodies
             (id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id,
              user_message, assistant_message, events_json, duration_ms, created_at)
         SELECT id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id,
                user_message, assistant_message, events_json, duration_ms, created_at
         FROM transcript_bodies WHERE created_at < NOW() - make_interval(days => $1)
         FOR UPDATE ON CONFLICT (id) DO NOTHING",
    )
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    report.record("session_transcripts_archive", "insert", archived);
    let deleted = sqlx::query(
        "DELETE FROM transcript_bodies b USING archived_transcript_bodies a
         WHERE a.id = b.id AND b.created_at < NOW() - make_interval(days => $1)",
    )
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    report.record("session_transcripts", "delete", deleted);
    tx.commit().await?;
    Ok(())
}

async fn retain_table_by_where(
    pool: &PgPool,
    report: &mut RetentionReport,
    table_name: &'static str,
    where_clause: &'static str,
    retention_days: i32,
) -> Result<()> {
    let deleted = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {table_name} WHERE {where_clause}"
    )))
    .bind(retention_days)
    .execute(pool)
    .await?;
    report.record(table_name, "delete", deleted);
    Ok(())
}

async fn retain_turns(pool: &PgPool, report: &mut RetentionReport) -> Result<()> {
    let mut tx = pool.begin().await?;

    let archived = sqlx::query(
        "INSERT INTO turns_archive \
             (turn_id, session_key, thread_id, thread_title, channel_id, agent_id, \
              provider, session_id, dispatch_id, started_at, finished_at, duration_ms, \
              input_tokens, cache_create_tokens, cache_read_tokens, output_tokens, created_at, \
              consumed_origin_ids, terminal_outcome, terminal_confirmed_at, retained_reason) \
         SELECT t.turn_id, t.session_key, t.thread_id, t.thread_title, t.channel_id, \
                t.agent_id, t.provider, t.session_id, t.dispatch_id, t.started_at, \
                t.finished_at, t.duration_ms, t.input_tokens, t.cache_create_tokens, \
                t.cache_read_tokens, t.output_tokens, t.created_at, \
                t.consumed_origin_ids, t.terminal_outcome, t.terminal_confirmed_at, t.retained_reason \
         FROM turns t \
         WHERE t.finished_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND NOT EXISTS ( \
               SELECT 1 FROM turns_archive a WHERE a.turn_id = t.turn_id \
           ) FOR UPDATE",
    )
    .bind(TURNS_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    report.record("turns_archive", "insert", archived);

    let deleted = sqlx::query(
        "DELETE FROM turns t \
         WHERE t.finished_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND EXISTS ( \
               SELECT 1 FROM turns_archive a WHERE a.turn_id = t.turn_id \
           )",
    )
    .bind(TURNS_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    report.record("turns", "delete", deleted);

    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Row;
    use std::time::Duration;

    const BIG_TOKENS: i64 = 3_000_000_000;

    async fn count(pool: &PgPool, sql: &'static str) -> i64 {
        sqlx::query(sql)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|err| panic!("count query `{sql}`: {err}"))
            .try_get::<i64, _>("n")
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn db_retention_pool_pressure_regression_pg() {
        use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
        use std::cell::Cell;

        tokio::time::pause();
        let started = tokio::time::Instant::now();
        tokio::select! {
            _ = yield_to_foreground(&|| true) => {}
            _ = tokio::time::sleep(WAIT_CAP + Duration::from_secs(1)) => {
                panic!("persistent pressure must not keep retention waiting forever");
            }
        }
        assert!(started.elapsed() >= WAIT_CAP);
        tokio::time::resume();

        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_pressure",
            "db_retention pressure and step commits",
        )
        .await;
        let pool = db.connect_and_migrate_with_max_connections(2).await;
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, created_at)
             VALUES ('pressure-turn', NOW() - INTERVAL '100 days')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut foreground = pool.acquire().await.unwrap();
        let has_pressure = || {
            let mut snapshot = crate::db::postgres::pressure_snapshot(&pool);
            snapshot.effective_reserve = 1;
            snapshot.should_yield()
        };
        assert!(has_pressure());
        let first_probe = Cell::new(false);
        let first_step_allowed = Cell::new(false);
        let next_step_allowed = Cell::new(false);
        let between_steps = tokio::sync::Notify::new();
        let pass = db_retention_pass(&pool, || {
            if !first_probe.replace(true) {
                return has_pressure();
            }
            if !first_step_allowed.get() {
                if has_pressure() {
                    return true;
                }
                first_step_allowed.set(true);
                return false;
            }
            if !next_step_allowed.get() {
                between_steps.notify_one();
                return true;
            }
            false
        });
        tokio::pin!(pass);
        assert!(futures::poll!(&mut pass).is_pending());
        assert!(
            first_probe.get(),
            "retention must check pressure before the first SQL step"
        );
        assert!(!first_step_allowed.get());
        foreground.return_to_pool().await;

        await_within(async {
            tokio::select! {
                _ = between_steps.notified() => {}
                result = &mut pass => panic!("retention passed the inter-step yield: {result:?}"),
            }
        }, WAIT_CAP).await;
        assert_eq!(
            count(&pool, "SELECT COUNT(*) AS n FROM session_transcripts_archive WHERE turn_id = 'pressure-turn'").await,
            1,
            "the first step must commit before yielding",
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*) AS n FROM session_transcripts").await,
            0
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*) AS n FROM pg_stat_activity
                    WHERE datname = current_database() AND pid <> pg_backend_pid()
                      AND xact_start IS NOT NULL"
            )
            .await,
            0,
            "no retention transaction may remain open across the yield",
        );

        next_step_allowed.set(true);
        let report = await_within(pass, WAIT_CAP).await.expect("retention pass");
        assert_eq!(
            report
                .get("session_transcripts", "delete")
                .unwrap()
                .rows_affected,
            1
        );
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_retention_preserves_permanent_outbox_dedupe_sentinels() {
        let Some(db) = crate::db::dispatch_test_db::DispatchPostgresTestDb::try_create(
            "agentdesk_db_retention_outbox_persistent_dedupe",
            "db_retention persistent outbox dedupe contract",
        )
        .await
        else {
            return;
        };
        let pool = db.connect_and_migrate().await;

        use crate::services::message_outbox::{
            OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
            enqueue_outbox_pg_returning_id_with_ttl,
        };
        let persistent_id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            &pool,
            OutboxMessage {
                target: "channel:1",
                content: "persistent",
                bot: "notify",
                source: "system",
                reason_code: Some("system:v1:retention-test:slot"),
                session_key: None,
            },
        )
        .await
        .expect("enqueue permanent sentinel");
        let ordinary_id = enqueue_outbox_pg_returning_id_with_ttl(
            &pool,
            OutboxMessage {
                target: "channel:1",
                content: "ordinary",
                bot: "notify",
                source: "system",
                reason_code: None,
                session_key: None,
            },
            0,
        )
        .await
        .expect("enqueue ordinary row")
        .expect("ordinary row inserted");
        let ttl_id = enqueue_outbox_pg_returning_id_with_ttl(
            &pool,
            OutboxMessage {
                target: "channel:1",
                content: "ttl-expired",
                bot: "notify",
                source: "system",
                reason_code: Some("retention-test-ttl"),
                session_key: None,
            },
            60,
        )
        .await
        .expect("enqueue TTL row")
        .expect("TTL row inserted");
        sqlx::query(
            "UPDATE message_outbox
             SET status = 'sent', sent_at = NOW() - INTERVAL '8 days',
                 created_at = NOW() - INTERVAL '8 days',
                 dedupe_expires_at = CASE WHEN id = $2
                     THEN NOW() - INTERVAL '7 days' ELSE dedupe_expires_at END
             WHERE id = ANY($1)",
        )
        .bind(vec![persistent_id, ordinary_id, ttl_id])
        .bind(ttl_id)
        .execute(&pool)
        .await
        .expect("age stale sent outbox rows");

        let report = db_retention_job(&pool).await.expect("retention pass");
        assert_eq!(
            report
                .get("message_outbox", "delete")
                .map(|entry| entry.rows_affected),
            Some(2)
        );
        let survivors: Vec<String> =
            sqlx::query_scalar("SELECT content FROM message_outbox ORDER BY content")
                .fetch_all(&pool)
                .await
                .expect("read outbox survivors");
        assert_eq!(survivors, vec!["persistent"]);

        pool.close().await;
        db.drop().await;
    }

    async fn seed_turn(pool: &PgPool, turn_id: &str, age_days: i32, tokens: i64) {
        sqlx::query(
            "INSERT INTO turns \
                 (turn_id, channel_id, started_at, finished_at, duration_ms, \
                  input_tokens, cache_create_tokens, cache_read_tokens, output_tokens) \
             VALUES ($1, 'chan', \
                     NOW() - ($2::INT || ' days')::INTERVAL, \
                     NOW() - ($2::INT || ' days')::INTERVAL, $3, $3, $3, $3, $3)",
        )
        .bind(turn_id)
        .bind(age_days)
        .bind(tokens)
        .execute(pool)
        .await
        .unwrap_or_else(|err| panic!("seed turns {turn_id}: {err}"));
    }

    async fn seed_fixtures(pool: &PgPool, stale_days: i32) {
        for (turn_id, age) in [("tle-old", stale_days), ("tle-new", 0)] {
            sqlx::query(
                "INSERT INTO turn_lifecycle_events \
                     (turn_id, channel_id, kind, severity, summary, created_at) \
                 VALUES ($1, 'chan', 'turn_start', 'info', 'seed', \
                         NOW() - ($2::INT || ' days')::INTERVAL)",
            )
            .bind(turn_id)
            .bind(age)
            .execute(pool)
            .await
            .unwrap_or_else(|err| panic!("seed turn_lifecycle_events {turn_id}: {err}"));
        }

        for (skill_id, age) in [("sk-old", stale_days), ("sk-new", 0)] {
            sqlx::query(
                "INSERT INTO skill_usage (skill_id, agent_id, session_key, used_at) \
                 VALUES ($1, 'agent', 'sess', NOW() - ($2::INT || ' days')::INTERVAL)",
            )
            .bind(skill_id)
            .bind(age)
            .execute(pool)
            .await
            .unwrap_or_else(|err| panic!("seed skill_usage {skill_id}: {err}"));
        }

        seed_turn(pool, "turn-old", stale_days, BIG_TOKENS).await;
        seed_turn(pool, "turn-new", 0, 20).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_retention_prunes_old_rows_archives_turns_and_is_idempotent() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_3865",
            "db_retention #3865 lifecycle/skill_usage/turns coverage",
        )
        .await;
        let pool = db.connect_and_migrate().await;

        seed_fixtures(&pool, 91).await;

        let report = db_retention_job(&pool).await.expect("live retention pass");

        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM turn_lifecycle_events"
            )
            .await,
            1,
            "stale turn_lifecycle_events row must be deleted"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM turn_lifecycle_events WHERE turn_id = 'tle-new'"
            )
            .await,
            1,
            "fresh turn_lifecycle_events row must survive"
        );

        assert_eq!(
            count(&pool, "SELECT COUNT(*)::BIGINT AS n FROM skill_usage").await,
            1,
            "stale skill_usage row must be deleted"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM skill_usage WHERE skill_id = 'sk-new'"
            )
            .await,
            1,
            "fresh skill_usage row must survive"
        );

        assert_eq!(
            count(&pool, "SELECT COUNT(*)::BIGINT AS n FROM turns").await,
            1,
            "stale turns row must be deleted"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM turns WHERE turn_id = 'turn-new'"
            )
            .await,
            1,
            "fresh turns row must survive"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM turns_archive WHERE turn_id = 'turn-old'"
            )
            .await,
            1,
            "stale turns row must be copied into turns_archive before deletion"
        );

        let archived_tokens: i64 =
            sqlx::query("SELECT input_tokens AS n FROM turns_archive WHERE turn_id = 'turn-old'")
                .fetch_one(&pool)
                .await
                .expect("read archived input_tokens")
                .try_get::<i64, _>("n")
                .expect("input_tokens is BIGINT");
        assert_eq!(
            archived_tokens, BIG_TOKENS,
            "archived input_tokens must preserve the >INT32 value without overflow"
        );

        assert_eq!(
            report
                .get("turn_lifecycle_events", "delete")
                .map(|t| t.rows_affected),
            Some(1)
        );
        assert_eq!(
            report.get("skill_usage", "delete").map(|t| t.rows_affected),
            Some(1)
        );
        assert_eq!(
            report
                .get("turns_archive", "insert")
                .map(|t| t.rows_affected),
            Some(1)
        );
        assert_eq!(
            report.get("turns", "delete").map(|t| t.rows_affected),
            Some(1)
        );

        let rerun = db_retention_job(&pool)
            .await
            .expect("second retention pass");
        assert_eq!(
            rerun
                .get("turns_archive", "insert")
                .map(|t| t.rows_affected),
            Some(0),
            "re-run must not duplicate turns_archive rows"
        );
        assert_eq!(
            rerun.get("turns", "delete").map(|t| t.rows_affected),
            Some(0),
            "re-run must delete no additional turns rows"
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*)::BIGINT AS n FROM turns_archive").await,
            1,
            "turns_archive must hold exactly one row after a double run"
        );

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_retention_keeps_skill_usage_rows_with_null_used_at() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_3865_nullusedat",
            "db_retention #3865 NULL used_at survival",
        )
        .await;
        let pool = db.connect_and_migrate().await;

        sqlx::query("INSERT INTO skill_usage (skill_id, used_at) VALUES ('sk-null', NULL)")
            .execute(&pool)
            .await
            .expect("seed NULL used_at row");
        sqlx::query(
            "INSERT INTO skill_usage (skill_id, used_at) \
             VALUES ('sk-stale', NOW() - INTERVAL '120 days')",
        )
        .execute(&pool)
        .await
        .expect("seed stale row");
        sqlx::query("INSERT INTO skill_usage (skill_id, used_at) VALUES ('sk-fresh', NOW())")
            .execute(&pool)
            .await
            .expect("seed fresh row");

        db_retention_job(&pool).await.expect("retention pass");

        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM skill_usage WHERE skill_id = 'sk-null'"
            )
            .await,
            1,
            "NULL used_at row must never be deleted by the time-window prune"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM skill_usage WHERE skill_id = 'sk-stale'"
            )
            .await,
            0,
            "stale skill_usage row must be deleted"
        );
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM skill_usage WHERE skill_id = 'sk-fresh'"
            )
            .await,
            1,
            "fresh skill_usage row must survive"
        );

        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn a_transcript_keeps_the_confirmed_duration_of_an_archived_turn_pg() {
        use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
        use crate::db::turns::{
            TerminalOutcome, TurnReceipt, measure_turn_receipt, record_turn_receipt,
        };
        use adk_runtime::services::transcript_view::list_transcripts_pg;
        use chrono::SubsecRound;

        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_duration",
            "db_retention archived turn duration",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        sqlx::query("INSERT INTO agents (id, name) VALUES ('reader', 'Reader')")
            .execute(&pool)
            .await
            .unwrap();
        let confirmed_at = (chrono::Utc::now() - chrono::Duration::days(91)).trunc_subsecs(0);
        let started_at = (confirmed_at - chrono::Duration::seconds(5)).to_rfc3339();
        for (turn_id, late_duration_ms) in [("measured-late", Some(9_000)), ("unmeasured", None)] {
            let receipt = TurnReceipt {
                turn_id,
                channel_id: "1",
                agent_id: None,
                provider: "antigravity",
                session_key: None,
                started_at: Some(&started_at),
                consumed_origin_ids: &[],
                outcome: TerminalOutcome::Completed,
                confirmed_at,
            };
            record_turn_receipt(&pool, &receipt).await.unwrap();
            measure_turn_receipt(&mut pool.acquire().await.unwrap(), &receipt)
                .await
                .unwrap();
            let entry = PersistSessionTranscript {
                turn_id,
                session_key: None,
                channel_id: Some("1"),
                agent_id: Some("reader"),
                provider: Some("antigravity"),
                user_message: "question",
                assistant_message: "answer",
                events: &[],
                duration_ms: late_duration_ms,
                turn_started_at_millis: None,
            };
            assert!(persist_turn_db(Some(&pool), entry).await.unwrap());
        }
        let durations = async || {
            let listed = list_transcripts_pg(&pool, "reader", 10, None);
            let listed = listed.await.unwrap().into_iter();
            listed.map(|view| view.duration_ms).collect::<Vec<_>>()
        };
        assert_eq!(durations().await, [Some(5_000); 2]);
        db_retention_job(&pool).await.unwrap();
        assert_eq!(durations().await, [Some(5_000); 2]);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quality_event_retention_rolls_turn_events_into_the_monthly_aggregate() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_turn_rollup",
            "observability quality retention turn rollup",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let seed = |kind: &'static str, aged: bool| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO agent_quality_event (event_type, created_at)
                     VALUES ($1::agent_quality_event_type,
                             CASE WHEN $2 THEN date_trunc('month', NOW() - INTERVAL '200 days')
                                  ELSE NOW() END)",
                )
                .bind(kind)
                .bind(aged)
                .execute(&pool)
                .await
                .expect("seed quality event");
            }
        };
        for (kind, aged) in [
            ("turn_start", true),
            ("turn_start", true),
            ("turn_complete", true),
            ("turn_error", true),
            ("review_pass", true),
            ("turn_complete", false),
        ] {
            seed(kind, aged).await;
        }
        let prune =
            crate::services::observability::retention::prune_quality_events_with_turn_rollup;

        assert_eq!(prune(&pool, 90).await.expect("first sweep"), 5);
        seed("turn_complete", true).await;
        assert_eq!(prune(&pool, 90).await.expect("second sweep"), 1);

        let row: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT total_turns, success_count, error_count, start_count
             FROM turn_analytics_monthly_aggregate",
        )
        .fetch_one(&pool)
        .await
        .expect("one month row");
        assert_eq!(row, (3, 2, 1, 2));
        let left = count(
            &pool,
            "SELECT COUNT(*)::BIGINT AS n FROM agent_quality_event",
        )
        .await;
        assert_eq!(left, 1, "the fresh event must survive");

        pool.close().await;
        db.drop().await;
    }

    async fn install_delete_fault(pool: &PgPool, table: &str) {
        let sql = format!(
            "CREATE FUNCTION refuse_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected delete fault'; END $$; \
             CREATE TRIGGER refuse_delete BEFORE DELETE ON {table} FOR EACH ROW EXECUTE FUNCTION refuse_delete()"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(pool)
            .await
            .expect("install delete fault");
    }

    async fn drop_delete_fault(pool: &PgPool, table: &str) {
        let sql = format!("DROP TRIGGER refuse_delete ON {table}; DROP FUNCTION refuse_delete()");
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(pool)
            .await
            .expect("drop delete fault");
    }

    async fn seed_aged_quality_event(pool: &PgPool, kind: &str) {
        sqlx::query(
            "INSERT INTO agent_quality_event (event_type, created_at)
             VALUES ($1::agent_quality_event_type, date_trunc('month', NOW() - INTERVAL '200 days'))",
        )
        .bind(kind)
        .execute(pool)
        .await
        .expect("seed aged quality event");
    }

    async fn turn_rollup(pool: &PgPool) -> Option<(i64, i64, i64, i64)> {
        sqlx::query_as(
            "SELECT total_turns, success_count, error_count, start_count
             FROM turn_analytics_monthly_aggregate",
        )
        .fetch_optional(pool)
        .await
        .expect("read turn rollup")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_production_quality_sweep_rolls_turn_events_up() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_quality_sweep",
            "observability quality sweep production path",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        seed_aged_quality_event(&pool, "turn_error").await;

        crate::services::observability::retention::sweep_pool(&pool).await;

        assert_eq!(turn_rollup(&pool).await, Some((1, 0, 1, 0)));
        let left = count(
            &pool,
            "SELECT COUNT(*)::BIGINT AS n FROM agent_quality_event",
        )
        .await;
        assert_eq!(left, 0);
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_quality_delete_rolls_nothing_up() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_quality_fault",
            "observability quality rollup delete fault",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        seed_aged_quality_event(&pool, "turn_complete").await;
        let prune =
            crate::services::observability::retention::prune_quality_events_with_turn_rollup;

        install_delete_fault(&pool, "agent_quality_event").await;
        assert!(
            prune(&pool, 90).await.is_err(),
            "the injected fault must fail the sweep"
        );
        assert_eq!(turn_rollup(&pool).await, None);
        let kept = count(
            &pool,
            "SELECT COUNT(*)::BIGINT AS n FROM agent_quality_event",
        )
        .await;
        assert_eq!(kept, 1, "the failed sweep must keep its source row");

        drop_delete_fault(&pool, "agent_quality_event").await;
        assert_eq!(prune(&pool, 90).await.expect("retry"), 1);
        assert_eq!(prune(&pool, 90).await.expect("empty rerun"), 0);
        assert_eq!(turn_rollup(&pool).await, Some((1, 1, 0, 0)));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_quality_sweeps_racing_on_one_event_count_it_once() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_quality_race",
            "observability quality rollup concurrent sweeps",
        )
        .await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        seed_aged_quality_event(&pool, "turn_complete").await;
        sqlx::query(
            "INSERT INTO turn_analytics_monthly_aggregate (month)
             VALUES (date_trunc('month', NOW() - INTERVAL '200 days')::DATE)",
        )
        .execute(&pool)
        .await
        .expect("seed month row");
        let mut locker = pool.begin().await.expect("begin locker");
        sqlx::query("SELECT 1 FROM turn_analytics_monthly_aggregate FOR UPDATE")
            .execute(&mut *locker)
            .await
            .expect("lock month row");

        let prune =
            crate::services::observability::retention::prune_quality_events_with_turn_rollup;
        let sweeps: Vec<_> = (0..2)
            .map(|_| {
                let pool = pool.clone();
                tokio::spawn(async move { prune(&pool, 90).await })
            })
            .collect();
        tokio::time::timeout(Duration::from_secs(10), async {
            while count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
                < 2
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("both sweeps must wait on a lock before the month row is released");
        locker.rollback().await.expect("release month row");

        let mut deleted = 0;
        for sweep in sweeps {
            deleted += sweep.await.expect("sweep task").expect("sweep");
        }
        assert_eq!(deleted, 1);
        assert_eq!(
            turn_rollup(&pool).await,
            Some((1, 1, 0, 0)),
            "the event must count once"
        );
        pool.close().await;
        db.drop().await;
    }
}
