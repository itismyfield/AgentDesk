use anyhow::{Result, anyhow};

use super::{RoutineRecord, RoutineStore};

impl RoutineStore {
    pub async fn list_routines(
        &self,
        agent_id: Option<&str>,
        status: Option<&str>,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(concat!(
            routine_select!(),
            r#"
            WHERE ($1::text IS NULL OR agent_id = $1)
              AND ($2::text IS NULL OR status = $2)
            ORDER BY created_at DESC, id ASC
            "#
        ))
        .bind(agent_id)
        .bind(status)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("list routines: {e}"))
    }

    pub async fn get_routine(&self, routine_id: &str) -> Result<Option<RoutineRecord>> {
        Self::get_routine_on(self.pool(), routine_id).await
    }

    pub(super) async fn get_routine_on(
        db: impl sqlx::PgExecutor<'_>,
        routine_id: &str,
    ) -> Result<Option<RoutineRecord>> {
        sqlx::query_as(concat!(routine_select!(), " WHERE r.id = $1"))
            .bind(routine_id)
            .fetch_optional(db)
            .await
            .map_err(|e| anyhow!("get routine {routine_id}: {e}"))
    }
}
