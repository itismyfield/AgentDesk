use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};
use sqlx::Row;

use super::super::execution_mode::map_definition_write_error;
use super::{
    PAUSE_REASON_MANUAL, ResumeRoutineRequiresNextDueAt, RoutineStore,
    resume_without_next_due_is_invalid,
};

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
        let write_error = |e| map_definition_write_error(format!("resume routine {routine_id}"), e);
        let result = match next_due_at {
            None => {
                let mut tx = self.pool.begin().await.map_err(write_error)?;
                let row = sqlx::query(
                    r#"
                    SELECT schedule, next_due_at
                    FROM routines
                    WHERE id = $1
                      AND status = 'paused'
                      AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen')
                      AND (expires_at IS NULL OR expires_at > clock_timestamp())
                    FOR UPDATE
                    "#,
                )
                .bind(routine_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(write_error)?;

                let Some(row) = row else {
                    return Ok(false);
                };

                let schedule: Option<String> = row.try_get("schedule").map_err(write_error)?;
                let existing_next_due_at: Option<DateTime<Utc>> =
                    row.try_get("next_due_at").map_err(write_error)?;
                if resume_without_next_due_is_invalid(schedule.as_deref(), existing_next_due_at) {
                    return Err(ResumeRoutineRequiresNextDueAt.into());
                }

                let result = sqlx::query(
                    r#"
                    UPDATE routines
                    SET status = 'enabled',
                        pause_reason = NULL,
                        updated_at = NOW()
                    WHERE id = $1
                      AND status = 'paused'
                      AND (expires_at IS NULL OR expires_at > clock_timestamp())
                    "#,
                )
                .bind(routine_id)
                .execute(&mut *tx)
                .await
                .map_err(write_error)?;
                tx.commit().await.map_err(write_error)?;
                result
            }
            Some(value) => sqlx::query(
                r#"
                UPDATE routines
                SET status = 'enabled',
                    pause_reason = NULL,
                    next_due_at = $2,
                    updated_at = NOW()
                WHERE id = $1
                  AND status = 'paused'
                  AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen')
                  AND (expires_at IS NULL OR expires_at > clock_timestamp())
                "#,
            )
            .bind(routine_id)
            .bind(value)
            .execute(&*self.pool)
            .await
            .map_err(write_error)?,
        };

        Ok(result.rows_affected() == 1)
    }
}
