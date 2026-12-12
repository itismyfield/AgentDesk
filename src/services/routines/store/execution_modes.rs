//! Execution definition reads and the claim-time `run_spec` pin.
use std::collections::HashMap;

use super::*;
use crate::services::routines::execution_mode::{ClaimDefinitionRow, StoredExecutionDefinition};
use crate::services::routines::execution_mode::{ProviderChoice, RunnerSpec};

impl RoutineStore {
    pub(super) async fn insert_scheduled_run(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        candidate: RoutineClaimCandidate,
    ) -> Result<ClaimedRoutineRun> {
        let run = self.insert_running_run(tx, candidate, false).await?;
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

    /// Checks the scheduler's claim against the turn assigned at launch.
    pub async fn owns_scheduled_turn(
        pool: &PgPool,
        routine_id: &str,
        run_id: &str,
        turn_id: &str,
    ) -> sqlx::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM routine_runs
             WHERE id = $1 AND routine_id = $2 AND turn_id = $3
               AND run_spec -> 'scheduled_start' = 'true'::jsonb)",
        )
        .bind(run_id)
        .bind(routine_id)
        .bind(turn_id)
        .fetch_one(pool)
        .await
    }

    /// Pins the definition the claiming transaction already locked onto the new run.
    pub(super) async fn pin_run_spec(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        run_id: &str,
        routine_id: &str,
        from_hook: bool,
    ) -> Result<()> {
        let row: ClaimDefinitionRow = sqlx::query_as(
            "SELECT id, execution_mode, runner, execution_strategy, script_ref,
                    headless_failure_notice_limit, agent_id, fallback_agent_id, max_retries,
                    discord_thread_id, timeout_secs, provider, model, execution_node
             FROM routines WHERE id = $1",
        )
        .bind(routine_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {routine_id}: read definition: {e}"))?;
        // Webhooks claim the delivery before loading the script registry.
        let placement = self
            .observe_placement(tx, row.definition.execution_node.as_deref(), !from_hook)
            .await?;
        let mut spec = row.run_spec();
        spec["placement"] = serde_json::to_value(placement)?;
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
                    headless_failure_notice_limit, execution_node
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

    pub async fn run_runner(&self, run_id: &str) -> Result<Option<RunnerSpec>> {
        let runner: Option<Option<Value>> =
            sqlx::query_scalar("SELECT run_spec -> 'runner' FROM routine_runs WHERE id = $1")
                .bind(run_id)
                .fetch_optional(&*self.pool)
                .await
                .map_err(|e| anyhow!("read routine run {run_id} runner: {e}"))?;
        Ok(runner
            .flatten()
            .and_then(|runner| serde_json::from_value(runner).ok()))
    }

    /// The provider and model pinned at claim; a run claimed before the pin inherits the primary.
    pub async fn run_provider_choice(&self, run_id: &str) -> Result<ProviderChoice> {
        let choice: Option<ProviderChoice> = sqlx::query_as(
            "SELECT run_spec ->> 'provider' AS provider, run_spec ->> 'model' AS model
             FROM routine_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("read routine run {run_id} provider choice: {e}"))?;
        choice.ok_or_else(|| anyhow!("routine run {run_id} not found while reading its provider"))
    }

    pub async fn load_provider_choices(
        &self,
        routine_ids: &[String],
    ) -> Result<HashMap<String, ProviderChoice>> {
        let rows: Vec<(String, Option<String>, Option<String>)> =
            sqlx::query_as("SELECT id, provider, model FROM routines WHERE id = ANY($1)")
                .bind(routine_ids)
                .fetch_all(&*self.pool)
                .await
                .map_err(|e| anyhow!("load routine provider choices: {e}"))?;
        Ok(rows
            .into_iter()
            .map(|(id, provider, model)| (id, ProviderChoice { provider, model }))
            .collect())
    }

    /// Whether the claim pinned "no second turn after a submitted one"; a run claimed before the
    /// pin existed keeps its retries.
    pub async fn run_forbids_retry_after_start(&self, run_id: &str) -> Result<bool> {
        Ok(self.delivery_policy(run_id).await?.0)
    }

    pub(in crate::services::routines) async fn delivery_policy(
        &self,
        run_id: &str,
    ) -> Result<(bool, Option<DateTime<Utc>>)> {
        let policy = sqlx::query_as(
            "SELECT COALESCE(run_spec ->> 'retry_after_start' = 'false', FALSE),
                    (run_spec->>'conditional_expires_at')::timestamptz
             FROM routine_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("read routine run {run_id} retry policy: {e}"))?;
        Ok(policy.unwrap_or_default())
    }

    /// Whether the claim pinned "no primary fallback" for a thread that cannot be prepared.
    pub async fn run_forbids_primary_fallback(&self, run_id: &str) -> Result<bool> {
        let forbidden: Option<bool> = sqlx::query_scalar(
            "SELECT COALESCE(run_spec ->> 'primary_fallback' = 'false', FALSE)
             FROM routine_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("read routine run {run_id} fallback policy: {e}"))?;
        Ok(forbidden.unwrap_or(false))
    }

    /// Explicit-mode runs refuse the legacy dynamic DM override; null-mode runs keep it.
    pub async fn run_forbids_dm_override(&self, run_id: &str) -> Result<bool> {
        let explicit: Option<bool> = sqlx::query_scalar(
            "SELECT run_spec ->> 'execution_mode' IS NOT NULL FROM routine_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("read routine run {run_id} execution mode: {e}"))?;
        Ok(explicit.unwrap_or(false))
    }
}

fn apply_run_spec(routine: &mut RoutineRecord, spec: &Value) {
    let text = |key: &str| spec.get(key).and_then(Value::as_str).map(str::to_string);
    let int = |key: &str| {
        spec.get(key)
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
    };
    if let Some(strategy) = text("execution_strategy") {
        routine.execution_strategy = strategy;
    }
    routine.agent_id = text("agent_id");
    routine.fallback_agent_id = text("fallback_agent_id");
    routine.discord_thread_id = text("discord_thread_id");
    routine.timeout_secs = int("timeout_secs");
    if let Some(max_retries) = int("max_retries") {
        routine.max_retries = max_retries;
    }
}
