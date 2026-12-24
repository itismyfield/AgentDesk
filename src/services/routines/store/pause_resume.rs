use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};

use super::super::execution_mode::map_definition_write_error;
use super::{PAUSE_REASON_MANUAL, ResumeRoutineRequiresNextDueAt, RoutineStore};

impl RoutineStore {
    /// Pause an enabled routine; already-paused rows are treated as an
    /// idempotent success so migrated launchd cutover scripts can safely call
    /// pause after attaching rows that default to paused.
    ///
    /// `next_due_at` is preserved on purpose (#2395). Clearing it here makes
    /// the resume PATCH-semantics meaningless for routines that only have an
    /// explicit one-shot `next_due_at` (no `schedule`): after pause/resume
    /// `{}`, the seeding path could not recover `next_due_at` because there
    /// is no `schedule` to derive it from. While `paused`, the row is
    /// excluded from `claim_due_runs` (status = 'enabled' guard), so the
    /// retained timestamp does not cause spurious dispatches.
    pub async fn pause_routine(&self, routine_id: &str) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routines
            SET status = 'paused',
                pause_reason = $2,
                updated_at = NOW()
            WHERE id = $1
              AND status IN ('enabled', 'paused')
              AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen')
            "#,
        )
        .bind(routine_id)
        .bind(PAUSE_REASON_MANUAL)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("pause routine {routine_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }

    /// Resume a paused routine.
    ///
    /// `next_due_at` follows PATCH semantics (#2395):
    /// - `None` → leave the existing `next_due_at` column untouched (callers
    ///   that POST `{}` no longer accidentally null the next-fire timestamp
    ///   and strand the routine).
    /// - `Some(Some(ts))` → set `next_due_at = ts`.
    /// - `Some(None)` → explicitly clear `next_due_at` (manual-only routines).
    pub async fn resume_routine(
        &self,
        routine_id: &str,
        next_due_at: Option<Option<DateTime<Utc>>>,
    ) -> Result<bool> {
        self.resume_paused(routine_id, None, next_due_at).await
    }

    pub async fn auto_resume_failure_paused_routine(
        &self,
        routine_id: &str,
        threshold: DateTime<Utc>,
    ) -> Result<bool> {
        self.resume_paused(routine_id, Some(threshold), None).await
    }

    async fn resume_paused(
        &self,
        routine_id: &str,
        failed_before: Option<DateTime<Utc>>,
        next_due_at: Option<Option<DateTime<Utc>>>,
    ) -> Result<bool> {
        let resumed: Option<(bool, bool)> = sqlx::query_as(
            r#"
            WITH target AS MATERIALIZED (
                SELECT id, $3 OR schedule IS NOT NULL OR next_due_at IS NOT NULL AS resumable
                FROM routines
                WHERE id = $1
                  AND status = 'paused'
                  AND CASE WHEN $2::timestamptz IS NULL
                           THEN COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen')
                           ELSE pause_reason = 'failure' AND updated_at < $2 END
                  AND (expires_at IS NULL OR expires_at > clock_timestamp())
                FOR UPDATE
            ),
            resumed AS (
                UPDATE routines r
                SET status = 'enabled',
                    pause_reason = NULL,
                    next_due_at = CASE WHEN $3 THEN $4 ELSE r.next_due_at END,
                    updated_at = NOW()
                FROM target
                WHERE r.id = target.id
                  AND target.resumable
                  AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp())
                RETURNING r.id
            )
            SELECT resumable, EXISTS(SELECT 1 FROM resumed) FROM target
            "#,
        )
        .bind(routine_id)
        .bind(failed_before)
        .bind(next_due_at.is_some())
        .bind(next_due_at.flatten())
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| map_definition_write_error(format!("resume routine {routine_id}"), e))?;
        match resumed {
            Some((false, _)) => Err(ResumeRoutineRequiresNextDueAt.into()),
            Some((true, resumed)) => Ok(resumed),
            None => Ok(false),
        }
    }
}
