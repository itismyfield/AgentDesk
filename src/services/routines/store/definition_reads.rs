use anyhow::{Result, anyhow};

use super::{RoutineRecord, RoutineStore};

impl RoutineStore {
    pub async fn list_routines(
        &self,
        agent_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(
            r#"
            SELECT id, agent_id, script_ref, name, status, execution_strategy,
                   schedule, next_due_at, last_run_at, last_result, checkpoint,
                   discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                   in_flight_run_id, pause_reason, post_prompt, wake_on_check, one_shot, expires_at,
                   created_at, updated_at
            FROM routines
            WHERE ($1::text IS NULL OR agent_id = $1)
              AND ($2::text IS NULL OR status = $2)
            ORDER BY created_at DESC, id ASC
            "#,
        )
        .bind(agent_id)
        .bind(status)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list routines: {e}"))
    }

    pub async fn get_routine(&self, routine_id: &str) -> Result<Option<RoutineRecord>> {
        sqlx::query_as(
            r#"
            SELECT id, agent_id, script_ref, name, status, execution_strategy,
                   schedule, next_due_at, last_run_at, last_result, checkpoint,
                   discord_thread_id, timeout_secs, fallback_agent_id, max_retries,
                   in_flight_run_id, pause_reason, post_prompt, wake_on_check, one_shot, expires_at,
                   created_at, updated_at
            FROM routines
            WHERE id = $1
            "#,
        )
        .bind(routine_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("get routine {routine_id}: {e}"))
    }
}
