use anyhow::{Result, anyhow};

use super::{RoutineRecord, RoutineStore};

impl RoutineStore {
    pub async fn list_routines(
        &self,
        agent_id: Option<&str>,
        status: Option<&str>,
        caller: super::RoutineRequester,
    ) -> Result<Vec<RoutineRecord>> {
        sqlx::query_as(concat!(
            routine_select!(),
            " WHERE ",
            requester_scope!(),
            " AND ($5::text IS NULL OR agent_id=$5) AND CASE WHEN $6::text IS NULL THEN status <> 'detached' ELSE status=$6 END
              ORDER BY created_at DESC, id ASC"
        ))
        .bind(caller.channel_id)
        .bind(caller.agent_id)
        .bind(caller.user_id)
        .bind(caller.is_owner)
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
