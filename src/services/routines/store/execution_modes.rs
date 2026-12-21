//! Execution definition reads and the claim-time `run_spec` pin.
use std::collections::HashMap;

use super::*;
use crate::services::routines::execution_mode::RunnerSpec;
use crate::services::routines::execution_mode::{ClaimDefinitionRow, StoredExecutionDefinition};

impl RoutineStore {
    pub(super) async fn insert_scheduled_run(
        tx: &mut Transaction<'_, Postgres>,
        candidate: RoutineClaimCandidate,
    ) -> Result<ClaimedRoutineRun> {
        let run = Self::insert_running_run(tx, candidate, false).await?;
        sqlx::query(
            "UPDATE routine_runs SET run_spec = jsonb_set(run_spec, '{scheduled_start}', 'true')
             WHERE id = $1",
        )
        .bind(&run.run_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| anyhow!("pin scheduled start for routine run {}: {e}", run.run_id))?;
        Ok(run)
    }

    /// Pins the definition the claiming transaction already locked onto the new run.
    pub(super) async fn pin_run_spec(
        tx: &mut Transaction<'_, Postgres>,
        run_id: &str,
        routine_id: &str,
        from_hook: bool,
    ) -> Result<()> {
        let row: ClaimDefinitionRow = sqlx::query_as(
            "SELECT id, execution_mode, runner, execution_strategy, script_ref,
                    headless_failure_notice_limit, agent_id, discord_thread_id, wake_on_check, expires_at
             FROM routines WHERE id = $1",
        )
        .bind(routine_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {routine_id}: read definition: {e}"))?;
        let mut spec = row.run_spec();
        if from_hook {
            spec["source"] = json!("hook");
        }
        sqlx::query("UPDATE routine_runs SET run_spec = $2 WHERE id = $1")
            .bind(run_id)
            .bind(spec)
            .execute(&mut **tx)
            .await
            .map_err(|e| anyhow!("claim routine {routine_id}: pin run_spec: {e}"))?;
        Ok(())
    }

    pub async fn load_execution_definitions(
        &self,
        routine_ids: &[String],
    ) -> Result<HashMap<String, StoredExecutionDefinition>> {
        let rows: Vec<StoredExecutionDefinition> = sqlx::query_as(
            "SELECT id, execution_mode, runner, execution_strategy, script_ref,
                    headless_failure_notice_limit
             FROM routines WHERE id = ANY($1)",
        )
        .bind(routine_ids)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("load routine execution definitions: {e}"))?;
        Ok(rows.into_iter().map(|row| (row.id.clone(), row)).collect())
    }

    /// The routine as `run_id` was claimed (pinned strategy, thread, agents) so a mid-run PATCH
    /// cannot retarget its session cleanup; runs with a NULL `run_spec` keep the live row.
    #[cfg(test)]
    pub async fn routine_as_claimed(
        &self,
        routine_id: &str,
        run_id: &str,
    ) -> Result<Option<RoutineRecord>> {
        let Some(mut routine) = self.get_routine(routine_id).await? else {
            return Ok(None);
        };
        let spec: Option<Option<Value>> = sqlx::query_scalar(
            "SELECT run_spec FROM routine_runs WHERE id = $1 AND routine_id = $2",
        )
        .bind(run_id)
        .bind(routine_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("read routine run {run_id} run_spec: {e}"))?;
        if let Some(spec) = spec.flatten() {
            apply_run_spec(&mut routine, &spec);
        }
        Ok(Some(routine))
    }

    /// The explicit execution mode pinned on `run_id` at claim; `None` for a null-mode run.
    pub async fn run_execution_mode(&self, run_id: &str) -> Result<Option<String>> {
        let mode: Option<Option<String>> = sqlx::query_scalar(
            "SELECT run_spec ->> 'execution_mode' FROM routine_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("read routine run {run_id} execution mode: {e}"))?;
        mode.ok_or_else(|| anyhow!("routine run {run_id} not found while reading its mode"))
    }

    pub(in crate::services::routines) async fn run_script_flags(
        &self,
        claimed: &ClaimedRoutineRun,
    ) -> Result<(bool, bool, bool)> {
        let spec: Option<Value> =
            sqlx::query_scalar("SELECT run_spec FROM routine_runs WHERE id = $1")
                .bind(&claimed.run_id)
                .fetch_one(&*self.pool)
                .await?;
        let spec = spec.unwrap_or_default();
        let wake = spec["wake_on_check"] == true;
        let has_deadline = !spec["expires_at"].is_null();
        if claimed.script_ref.is_empty()
            || spec["execution_mode"] == "headless"
            || super::super::action::retired_target(&spec)
            || (wake && spec["scheduled_start"] != true)
        {
            return Ok((false, wake, has_deadline));
        }
        let has_runner = match spec.get("runner") {
            None | Some(Value::Null) => true,
            Some(runner) => RunnerSpec::deserialize(runner).is_ok(),
        };
        Ok((has_runner, wake, has_deadline))
    }
}
#[cfg(test)]
fn apply_run_spec(routine: &mut RoutineRecord, spec: &Value) {
    let text = |key: &str| spec.get(key).and_then(Value::as_str).map(str::to_string);
    routine.agent_id = text("agent_id");
    routine.discord_thread_id = text("discord_thread_id");
}
