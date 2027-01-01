use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};

use super::super::execution_mode::map_definition_write_error;
use super::{PAUSE_REASON_MANUAL, ResumeRoutineRequiresNextDueAt, RoutineStore};

impl RoutineStore {
    pub async fn pause_routine(
        &self,
        routine_id: &str,
        caller: super::RoutineRequester,
    ) -> Result<bool> {
        let result = sqlx::query(concat!(
            "UPDATE routines SET status = 'paused', pause_reason = $6, updated_at = NOW()
             WHERE id = $5 AND status IN ('enabled', 'paused')
               AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen') AND ",
            requester_scope!()
        ))
        .bind(caller.channel_id)
        .bind(caller.agent_id)
        .bind(caller.user_id)
        .bind(caller.is_owner)
        .bind(routine_id)
        .bind(PAUSE_REASON_MANUAL)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("pause routine {routine_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }

    pub async fn resume_routine(
        &self,
        routine_id: &str,
        next_due_at: Option<Option<DateTime<Utc>>>,
        caller: super::RoutineRequester,
    ) -> Result<bool> {
        self.resume_paused(routine_id, None, next_due_at, caller)
            .await
    }

    pub async fn auto_resume_failure_paused_routine(
        &self,
        routine_id: &str,
        threshold: DateTime<Utc>,
    ) -> Result<bool> {
        self.resume_paused(routine_id, Some(threshold), None, Default::default())
            .await
    }

    async fn resume_paused(
        &self,
        routine_id: &str,
        failed_before: Option<DateTime<Utc>>,
        next_due_at: Option<Option<DateTime<Utc>>>,
        caller: super::RoutineRequester,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let resumed: Option<(bool, bool)> = sqlx::query_as(concat!(
            r#"
            WITH target AS MATERIALIZED (
                SELECT id, $7 OR schedule IS NOT NULL OR next_due_at IS NOT NULL AS resumable
                FROM routines
                WHERE id = $5 AND "#,
            requester_scope!(),
            r#"
                  AND status = 'paused'
                  AND CASE WHEN $6::timestamptz IS NULL
                           THEN COALESCE(pause_reason, '') NOT IN ('completed', 'expired', 'screen')
                           ELSE pause_reason = 'failure' AND updated_at < $6 END
                  AND (expires_at IS NULL OR expires_at > clock_timestamp())
                FOR UPDATE
            ),
            resumed AS (
                UPDATE routines r
                SET status = 'enabled',
                    pause_reason = NULL,
                    next_due_at = CASE WHEN $7 THEN $8 ELSE r.next_due_at END,
                    updated_at = NOW()
                FROM target
                WHERE r.id = target.id
                  AND target.resumable
                  AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp())
                RETURNING r.id
            )
            SELECT resumable, EXISTS(SELECT 1 FROM resumed) FROM target
            "#
        ))
        .bind(caller.channel_id)
        .bind(caller.agent_id)
        .bind(caller.user_id)
        .bind(caller.is_owner)
        .bind(routine_id)
        .bind(failed_before)
        .bind(next_due_at.is_some())
        .bind(next_due_at.flatten())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| map_definition_write_error(format!("resume routine {routine_id}"), e))?;
        if matches!(resumed, Some((true, true))) && next_due_at.is_some() {
            Self::respect_rest(&mut tx, routine_id, &self.default_timezone).await?;
        }
        tx.commit().await?;
        match resumed {
            Some((false, _)) => Err(ResumeRoutineRequiresNextDueAt.into()),
            Some((true, resumed)) => Ok(resumed),
            None => Ok(false),
        }
    }
}
