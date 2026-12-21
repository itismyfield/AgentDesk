//! Aged terminal auto-queue entries and completed dispatches leave the hot tables.

use super::*;

// Entries end as done/skipped/failed/user_cancelled; only a finished run's entries go,
// because an active or paused run still reads its own.
pub(super) async fn retain_auto_queue_entries(
    pool: &PgPool,
    dry_run: bool,
    report: &mut RetentionReport,
) -> Result<()> {
    if dry_run {
        let would = sqlx::query(
            "SELECT COUNT(*)::BIGINT AS n FROM auto_queue_entries e \
             WHERE e.status IN ('done', 'skipped', 'failed', 'user_cancelled') \
               AND e.completed_at IS NOT NULL \
               AND e.completed_at < NOW() - ($1::INT || ' days')::INTERVAL \
               AND EXISTS (SELECT 1 FROM auto_queue_runs r \
                           WHERE r.id = e.run_id AND r.status IN ('completed', 'cancelled'))",
        )
        .bind(AUTO_QUEUE_RETENTION_DAYS)
        .fetch_one(pool)
        .await?;
        let n: i64 = would.try_get("n").unwrap_or(0);
        report.push(TableReport {
            table_name: "auto_queue_entries",
            action: "delete_would",
            rows_affected: n,
        });
        return Ok(());
    }

    let del = sqlx::query(
        "DELETE FROM auto_queue_entries e \
         WHERE e.status IN ('done', 'skipped', 'failed', 'user_cancelled') \
           AND e.completed_at IS NOT NULL \
           AND e.completed_at < NOW() - ($1::INT || ' days')::INTERVAL \
           AND EXISTS (SELECT 1 FROM auto_queue_runs r \
                       WHERE r.id = e.run_id AND r.status IN ('completed', 'cancelled'))",
    )
    .bind(AUTO_QUEUE_RETENTION_DAYS)
    .execute(pool)
    .await?;
    report.push(TableReport {
        table_name: "auto_queue_entries",
        action: "delete",
        rows_affected: del.rows_affected() as i64,
    });
    Ok(())
}

pub(super) async fn retain_task_dispatches(
    pool: &PgPool,
    dry_run: bool,
    report: &mut RetentionReport,
) -> Result<()> {
    retain_table_by_where(pool,dry_run,report,"task_dispatches","status = 'completed' AND completed_at IS NOT NULL AND completed_at < NOW() - ($1::INT || ' days')::INTERVAL", DISPATCH_RETENTION_DAYS).await
}
