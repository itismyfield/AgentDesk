//! DB retention pass: archives, aggregates or deletes aged rows per table, recording each
//! step as a [`TableReport`]. Windows are the `*_RETENTION_DAYS` constants; the policy is
//! described in `docs/storage-retention.md`. `kanban_cards` is never touched: done cards
//! are permanent history. `intake_outbox` candidates are only counted, never deleted.
//!
//! With `dry_run = true` every DELETE becomes a `SELECT COUNT(*)` and no archive or
//! aggregate write runs, so the DB is untouched.

mod queue_and_dispatch;
mod record_caps;
use anyhow::Result;
use serde::Serialize;
use sqlx::{PgPool, Row};

/// Per-table outcome of a single retention pass.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct TableReport {
    pub table_name: &'static str,
    pub action: &'static str,
    pub rows_affected: i64,
}

/// Retention outcomes and the separate intake candidate counts.
#[derive(Debug, Clone, Serialize, Default)]
pub struct RetentionReport {
    pub dry_run: bool,
    pub tables: Vec<TableReport>,
}

impl RetentionReport {
    fn push(&mut self, entry: TableReport) {
        self.tables.push(entry);
    }

    /// Flat summary for log lines: `"tbl:action=N"` pairs.
    pub fn summary(&self) -> Vec<String> {
        self.tables
            .iter()
            .map(|t| format!("{}:{}={}", t.table_name, t.action, t.rows_affected))
            .collect()
    }

    /// Total rows deleted across all operations (excludes aggregate inserts).
    pub fn total_deleted(&self) -> i64 {
        self.tables
            .iter()
            .filter(|t| t.action == "delete" || t.action == "delete_would")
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

const TRANSCRIPT_RETENTION_DAYS: i32 = 90;
const OUTBOX_RETENTION_DAYS: i32 = 7;
const AUTO_QUEUE_RETENTION_DAYS: i32 = 30;
const DISPATCH_RETENTION_DAYS: i32 = 90;
const TURN_LIFECYCLE_RETENTION_DAYS: i32 = 30; // operational telemetry, several rows per turn
const SKILL_USAGE_RETENTION_DAYS: i32 = 90; // dashboard analytics
const TURNS_RETENTION_DAYS: i32 = 90; // token/cost analytics, archived before delete
// Archive rows go 180 days after the original `created_at`; how long a row stays after
// archiving depends on when the weekly job runs.
const TRANSCRIPT_ARCHIVE_RETENTION_DAYS: i32 = TRANSCRIPT_RETENTION_DAYS + 90;
const RUNTIME_DECISIONS_RETENTION_DAYS: i32 = 90; // supervisor audit log
const SLO_AGGREGATES_RETENTION_DAYS: i32 = 90; // SLO trend history
const AUDIT_RECORD_RETENTION_DAYS: i32 = 180; // audit, recovery-audit and termination logs
const API_FRICTION_EVENT_RETENTION_DAYS: i32 = 90; // repeat-pattern detection window
const MEMENTO_FEEDBACK_STATS_RETENTION_DAYS: i32 = 90; // feedback totals window
const DISPATCH_EVENT_RETENTION_DAYS: i32 = 90; // status-transition log of any dispatch
const REDRIVE_AUDIT_RETENTION_DAYS: i32 = 90; // outbox redrive idempotency ledger
const ENTRY_TRANSITION_RETENTION_DAYS: i32 = 90; // auto-queue entry status transitions
const DELIVERY_EVENT_RETENTION_DAYS: i32 = 90; // dispatch delivery attempts
const REVIEW_TUNING_RETENTION_DAYS: i32 = 90; // review tuning outcomes (the aggregate reads 30 days)
const REVIEW_DECISION_RETENTION_DAYS: i32 = 90; // review decision items, on `decided_at`
const CHECKPOINT_EVENT_RETENTION_DAYS: i32 = 90; // agent recovery checkpoint WAL, on `at`
const SERVER_CAMPAIGN_KEEP_ROWS: i32 = 5_000; // newest rows per campaign, current run kept whole
const API_FRICTION_ISSUE_RETENTION_DAYS: i32 = 365; // after the fingerprint's events are gone
// `find_origin_receipt` looks up archived turns with no age bound, so keep them well past
// the 90-day hot window.
const TURNS_ARCHIVE_RETENTION_DAYS: i32 = 365;
/// Runs every retention policy once. With `dry_run = true` it runs only
/// `SELECT COUNT(*)` probes.
pub async fn db_retention_job(pool: &PgPool, dry_run: bool) -> Result<RetentionReport> {
    db_retention_pass(pool, dry_run, || {
        crate::db::postgres::background_should_yield(pool)
    })
    .await
}

async fn db_retention_pass(
    pool: &PgPool,
    dry_run: bool,
    should_yield: impl Fn() -> bool,
) -> Result<RetentionReport> {
    let mut report = RetentionReport {
        dry_run,
        tables: Vec::with_capacity(12),
    };

    // `agent_quality_event` is owned by the hourly observability retention sweep.
    yield_to_foreground(&should_yield).await;
    retain_session_transcripts(pool, dry_run, &mut report).await?;
    yield_to_foreground(&should_yield).await;
    retain_table_by_where(
        pool,
        dry_run,
        &mut report,
        "message_outbox",
        "sent_at IS NOT NULL AND sent_at < NOW() - ($1::INT || ' days')::INTERVAL AND NOT (dedupe_key IS NOT NULL AND dedupe_expires_at IS NULL)",
        OUTBOX_RETENTION_DAYS,
    )
    .await?;
    yield_to_foreground(&should_yield).await;
    queue_and_dispatch::retain_auto_queue_entries(pool, dry_run, &mut report).await?;
    yield_to_foreground(&should_yield).await;
    queue_and_dispatch::retain_task_dispatches(pool, dry_run, &mut report).await?;
    yield_to_foreground(&should_yield).await;
    retain_table_by_where(
        pool,
        dry_run,
        &mut report,
        "turn_lifecycle_events",
        "created_at < NOW() - ($1::INT || ' days')::INTERVAL",
        TURN_LIFECYCLE_RETENTION_DAYS,
    )
    .await?;
    yield_to_foreground(&should_yield).await;
    retain_table_by_where(
        pool,
        dry_run,
        &mut report,
        "skill_usage",
        "used_at IS NOT NULL AND used_at < NOW() - ($1::INT || ' days')::INTERVAL",
        SKILL_USAGE_RETENTION_DAYS,
    )
    .await?;
    yield_to_foreground(&should_yield).await;
    retain_turns(pool, dry_run, &mut report).await?;
    yield_to_foreground(&should_yield).await;
    record_caps::retain(pool, dry_run, &mut report).await?;
    yield_to_foreground(&should_yield).await;

    tracing::info!(
        dry_run,
        total_deleted = report.total_deleted(),
        table_count = report.tables.len(),
        "[db_retention] pass complete"
    );
    Ok(report)
}

/// Waits up to 30 seconds for foreground headroom before a retention step.
async fn yield_to_foreground(should_yield: &impl Fn() -> bool) {
    for _ in 0..30 {
        if !should_yield() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

async fn retain_session_transcripts(
    pool: &PgPool,
    dry_run: bool,
    report: &mut RetentionReport,
) -> Result<()> {
    if dry_run {
        let would = sqlx::query(
            "SELECT COUNT(*)::BIGINT AS n FROM session_transcripts \
             WHERE created_at < NOW() - ($1::INT || ' days')::INTERVAL",
        )
        .bind(TRANSCRIPT_RETENTION_DAYS)
        .fetch_one(pool)
        .await?;
        let n: i64 = would.try_get("n").unwrap_or(0);
        report.push(TableReport {
            table_name: "session_transcripts",
            action: "archive_would",
            rows_affected: n,
        });
        return Ok(());
    }

    // INSERT … SELECT … WHERE NOT EXISTS keeps re-runs idempotent.
    let archived = sqlx::query(
        "INSERT INTO session_transcripts_archive \
             (id, turn_id, session_key, channel_id, agent_id, provider, dispatch_id, \
              user_message, assistant_message, events_json, duration_ms, created_at) \
         SELECT s.id, s.turn_id, s.session_key, s.channel_id, s.agent_id, s.provider, \
                s.dispatch_id, s.user_message, s.assistant_message, s.events_json, \
                s.duration_ms, s.created_at \
         FROM session_transcripts s \
         WHERE s.created_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND NOT EXISTS ( \
               SELECT 1 FROM session_transcripts_archive a WHERE a.id = s.id \
           )",
    )
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .execute(pool)
    .await?;
    report.push(TableReport {
        table_name: "session_transcripts_archive",
        action: "insert",
        rows_affected: archived.rows_affected() as i64,
    });

    let del = sqlx::query(
        "DELETE FROM session_transcripts \
         WHERE created_at < NOW() - ($1::INT || ' days')::INTERVAL",
    )
    .bind(TRANSCRIPT_RETENTION_DAYS)
    .execute(pool)
    .await?;
    report.push(TableReport {
        table_name: "session_transcripts",
        action: "delete",
        rows_affected: del.rows_affected() as i64,
    });
    Ok(())
}

async fn retain_table_by_where(
    pool: &PgPool,
    dry_run: bool,
    report: &mut RetentionReport,
    table_name: &'static str,
    where_clause: &'static str,
    retention_days: i32,
) -> Result<()> {
    if dry_run {
        let would = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*)::BIGINT AS n FROM {table_name} WHERE {where_clause}"
        )))
        .bind(retention_days)
        .fetch_one(pool)
        .await?;
        let n: i64 = would.try_get("n").unwrap_or(0);
        report.push(TableReport {
            table_name,
            action: "delete_would",
            rows_affected: n,
        });
        return Ok(());
    }

    let del = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {table_name} WHERE {where_clause}"
    )))
    .bind(retention_days)
    .execute(pool)
    .await?;
    report.push(TableReport {
        table_name,
        action: "delete",
        rows_affected: del.rows_affected() as i64,
    });
    Ok(())
}

// Both steps share one transaction, so `NOW()` gives them the same cutoff, and the
// DELETE's EXISTS guard only removes rows already copied to `turns_archive`.
async fn retain_turns(pool: &PgPool, dry_run: bool, report: &mut RetentionReport) -> Result<()> {
    if dry_run {
        let would = sqlx::query(
            "SELECT COUNT(*)::BIGINT AS n FROM turns \
             WHERE finished_at < NOW() - ($1::INT || ' days')::INTERVAL",
        )
        .bind(TURNS_RETENTION_DAYS)
        .fetch_one(pool)
        .await?;
        let n: i64 = would.try_get("n").unwrap_or(0);
        report.push(TableReport {
            table_name: "turns",
            action: "archive_would",
            rows_affected: n,
        });
        return Ok(());
    }

    let mut tx = pool.begin().await?;

    // INSERT … SELECT … WHERE NOT EXISTS keeps re-runs idempotent.
    let archived = sqlx::query(
        "INSERT INTO turns_archive \
             (turn_id, session_key, thread_id, thread_title, channel_id, agent_id, \
              provider, session_id, dispatch_id, started_at, finished_at, duration_ms, \
              input_tokens, cache_create_tokens, cache_read_tokens, output_tokens, created_at, \
              consumed_origin_ids, terminal_outcome, terminal_confirmed_at) \
         SELECT t.turn_id, t.session_key, t.thread_id, t.thread_title, t.channel_id, \
                t.agent_id, t.provider, t.session_id, t.dispatch_id, t.started_at, \
                t.finished_at, t.duration_ms, t.input_tokens, t.cache_create_tokens, \
                t.cache_read_tokens, t.output_tokens, t.created_at, \
                t.consumed_origin_ids, t.terminal_outcome, t.terminal_confirmed_at \
         FROM turns t \
         WHERE t.finished_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND NOT EXISTS ( \
               SELECT 1 FROM turns_archive a WHERE a.turn_id = t.turn_id \
           )",
    )
    .bind(TURNS_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    report.push(TableReport {
        table_name: "turns_archive",
        action: "insert",
        rows_affected: archived.rows_affected() as i64,
    });

    let del = sqlx::query(
        "DELETE FROM turns t \
         WHERE t.finished_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND EXISTS ( \
               SELECT 1 FROM turns_archive a WHERE a.turn_id = t.turn_id \
           )",
    )
    .bind(TURNS_RETENTION_DAYS)
    .execute(&mut *tx)
    .await?;
    report.push(TableReport {
        table_name: "turns",
        action: "delete",
        rows_affected: del.rows_affected() as i64,
    });

    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Exceeds `i32::MAX`; archiving it fails unless the archive token columns are BIGINT.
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
        let pass = db_retention_pass(&pool, false, || {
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

        let dry = db_retention_job(&pool, true)
            .await
            .expect("dry-run retention pass");
        assert_eq!(
            dry.get("message_outbox", "delete_would")
                .map(|entry| entry.rows_affected),
            Some(2),
            "dry-run must exclude the permanent sentinel"
        );

        let report = db_retention_job(&pool, false)
            .await
            .expect("retention pass");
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

    /// Inserts one `turns` row aged on `finished_at`, with `tokens` in the duration and
    /// token columns.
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

    /// Seeds one stale and one fresh row in each of the three tables; the stale
    /// `turns` row carries [`BIG_TOKENS`].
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

        // 91 days is past every policy window (max is 90d).
        seed_fixtures(&pool, 91).await;

        let dry = db_retention_job(&pool, true)
            .await
            .expect("dry-run retention pass");
        assert_eq!(
            count(
                &pool,
                "SELECT COUNT(*)::BIGINT AS n FROM turn_lifecycle_events"
            )
            .await,
            2,
            "dry-run must not delete turn_lifecycle_events rows"
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*)::BIGINT AS n FROM skill_usage").await,
            2,
            "dry-run must not delete skill_usage rows"
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*)::BIGINT AS n FROM turns").await,
            2,
            "dry-run must not delete turns rows"
        );
        assert_eq!(
            count(&pool, "SELECT COUNT(*)::BIGINT AS n FROM turns_archive").await,
            0,
            "dry-run must not archive turns rows"
        );
        assert_eq!(
            dry.get("turn_lifecycle_events", "delete_would")
                .map(|t| t.rows_affected),
            Some(1)
        );
        assert_eq!(
            dry.get("skill_usage", "delete_would")
                .map(|t| t.rows_affected),
            Some(1)
        );
        assert_eq!(
            dry.get("turns", "archive_would").map(|t| t.rows_affected),
            Some(1)
        );

        let report = db_retention_job(&pool, false)
            .await
            .expect("live retention pass");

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

        let rerun = db_retention_job(&pool, false)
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

        db_retention_job(&pool, false)
            .await
            .expect("retention pass");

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

    async fn ids(pool: &PgPool, sql: &'static str) -> Vec<String> {
        sqlx::query_scalar(sql)
            .fetch_all(pool)
            .await
            .unwrap_or_else(|err| panic!("id query `{sql}`: {err}"))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn db_retention_deletes_aged_terminal_entries_of_finished_runs_only() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_db_retention_terminal_entries",
            "db_retention terminal auto-queue entries",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO kanban_cards (id, title) SELECT 'card-' || n, 'c' FROM generate_series(1, 7) n;
             INSERT INTO auto_queue_runs (id, status) VALUES ('run-done', 'completed'), ('run-live', 'active');
             INSERT INTO auto_queue_entries (id, run_id, kanban_card_id, status, completed_at) VALUES
                 ('e-done', 'run-done', 'card-1', 'done', NOW() - INTERVAL '40 days'),
                 ('e-failed', 'run-done', 'card-2', 'failed', NOW() - INTERVAL '40 days'),
                 ('e-skipped', 'run-done', 'card-3', 'skipped', NOW() - INTERVAL '40 days'),
                 ('e-cancelled', 'run-done', 'card-4', 'user_cancelled', NOW() - INTERVAL '40 days'),
                 ('e-fresh', 'run-done', 'card-5', 'done', NOW() - INTERVAL '5 days'),
                 ('e-pending', 'run-done', 'card-6', 'pending', NULL),
                 ('e-live-run', 'run-live', 'card-7', 'done', NOW() - INTERVAL '40 days');",
        )
        .execute(&pool)
        .await
        .expect("seed auto-queue entries");

        let dry = db_retention_job(&pool, true).await.expect("dry-run pass");
        let would = dry.get("auto_queue_entries", "delete_would");
        assert_eq!(would.map(|t| t.rows_affected), Some(4));
        let report = db_retention_job(&pool, false)
            .await
            .expect("retention pass");
        let deleted = report.get("auto_queue_entries", "delete");
        assert_eq!(deleted.map(|t| t.rows_affected), Some(4));
        assert_eq!(
            ids(&pool, "SELECT id FROM auto_queue_entries ORDER BY id").await,
            ["e-fresh", "e-live-run", "e-pending"]
        );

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
