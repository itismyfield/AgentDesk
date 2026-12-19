//! Save a thread only into the definition that selected its agent and provider.
use super::*;

impl RoutineStore {
    pub async fn update_choice_discord_thread_id(
        &self,
        routine_id: &str,
        thread_id: &str,
        agent_id: &str,
        choice: &ProviderChoice,
    ) -> Result<bool> {
        let thread = thread_id.trim();
        if thread.is_empty() {
            return Err(anyhow!("discord_thread_id must not be empty"));
        }
        let found: Option<i32> = sqlx::query_scalar(
            "WITH routine AS (
                UPDATE routines SET discord_thread_id = $2, updated_at = NOW()
                WHERE id = $1 AND status <> 'detached'
                  AND agent_id IS NOT DISTINCT FROM $3::text
                  AND provider IS NOT DISTINCT FROM $4::text
                RETURNING in_flight_run_id
             ), pinned AS (
                UPDATE routine_runs rr
                SET run_spec = jsonb_set(rr.run_spec, '{discord_thread_id}', to_jsonb($2::text))
                FROM routine WHERE rr.id = routine.in_flight_run_id
                  AND rr.status = 'running' AND rr.run_spec IS NOT NULL
                  AND rr.run_spec ->> 'agent_id' IS NOT DISTINCT FROM $3::text
                  AND rr.run_spec ->> 'provider' IS NOT DISTINCT FROM $4::text
             ) SELECT 1 FROM routine",
        )
        .bind(routine_id)
        .bind(thread)
        .bind(agent_id)
        .bind(&choice.provider)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|error| anyhow!("save routine {routine_id} provider thread: {error}"))?;
        Ok(found.is_some())
    }
}
