use anyhow::{Result, anyhow};

use super::RoutineStore;

impl RoutineStore {
    pub async fn detach_routine(
        &self,
        routine_id: &str,
        caller: super::RoutineRequester,
    ) -> Result<bool> {
        let result = sqlx::query(concat!(
            "UPDATE routines
            SET status = 'detached',
                next_due_at = NULL,
                updated_at = NOW()
            WHERE id = $4 AND ",
            requester_scope!(),
            "
              AND status <> 'detached'
              AND in_flight_run_id IS NULL
            "
        ))
        .bind(caller.channel_id)
        .bind(caller.agent_id)
        .bind(caller.user_id)
        .bind(routine_id)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("detach routine {routine_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }
}
