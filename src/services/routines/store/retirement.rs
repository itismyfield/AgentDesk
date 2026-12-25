use anyhow::{Result, anyhow};

use super::RoutineStore;

impl RoutineStore {
    pub async fn detach_routine(&self, routine_id: &str) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routines
            SET status = 'detached',
                next_due_at = NULL,
                updated_at = NOW()
            WHERE id = $1
              AND status <> 'detached'
              AND in_flight_run_id IS NULL
            "#,
        )
        .bind(routine_id)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("detach routine {routine_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }
}
