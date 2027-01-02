use std::collections::HashMap;

use super::*;
use crate::services::routines::execution_mode::{
    ClaimDefinitionRow, RoutineExecutionMode, RunnerSpec, StoredExecutionDefinition,
};

impl RoutineStore {
    pub(super) async fn insert_scheduled_run(
        tx: &mut Transaction<'_, Postgres>,
        candidate: ClaimedRoutineRun,
    ) -> Result<ClaimedRoutineRun> {
        let run = Self::insert_running_run(tx, candidate, false).await?;
        sqlx::query(
            "WITH due AS (
                 SELECT r.id, COALESCE(prior.retry_count + 1, 0) AS retry_count,
                        COALESCE(prior.run_spec -> 'scheduled_for',
                                 to_jsonb(EXTRACT(EPOCH FROM r.next_due_at))) AS scheduled_for
                 FROM routines r
                 LEFT JOIN LATERAL (
                     SELECT retry_count, run_spec FROM routine_runs
                     WHERE routine_id = r.id AND status = 'failed' AND next_retry_at = r.next_due_at
                     ORDER BY started_at DESC LIMIT 1) prior ON TRUE)
             UPDATE routine_runs rr SET retry_count = due.retry_count,
                 run_spec = COALESCE(tried.location, '{}'::jsonb) || rr.run_spec || jsonb_build_object(
                     'scheduled_start', TRUE, 'scheduled_for', due.scheduled_for)
             FROM due LEFT JOIN LATERAL (
                 SELECT jsonb_strip_nulls(jsonb_build_object(
                     'node', run_spec->'node', 'input_provider', run_spec->'input_provider',
                     'input_channel_id', run_spec->'input_channel_id',
                     'input_thread_id', run_spec->'input_thread_id',
                     'input_origin', run_spec->'input_origin')) AS location
                 FROM routine_runs
                 WHERE routine_id = due.id AND status IN ('failed', 'interrupted')
                   AND run_spec->'scheduled_for' = due.scheduled_for
                   AND run_spec ? 'input_origin' AND NOT run_spec ? 'watch_checkpoint'
                 ORDER BY started_at DESC LIMIT 1) tried ON TRUE
             WHERE rr.id = $1 AND due.id = rr.routine_id",
        )
        .bind(&run.run_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| anyhow!("pin scheduled start for routine run {}: {e}", run.run_id))?;
        Ok(run)
    }

    pub(super) async fn pin_run_spec(
        tx: &mut Transaction<'_, Postgres>,
        run_id: &str,
        routine_id: &str,
        from_hook: bool,
    ) -> Result<()> {
        let row: ClaimDefinitionRow = sqlx::query_as(
            "SELECT id, execution_mode, runner, execution_strategy, script_ref, provider, model,
                    headless_failure_notice_limit, agent_id, discord_thread_id, post_prompt, source_message_url,
                    wake_on_check, one_shot, expires_at
             FROM routines WHERE id = $1",
        )
        .bind(routine_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| anyhow!("claim routine {routine_id}: read definition: {e}"))?;
        let mut spec = row.run_spec();
        if row.one_shot {
            spec["one_shot"] = json!(true);
        }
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
            "SELECT id, execution_mode, runner, execution_strategy, script_ref, agent_id, provider, model,
                    headless_failure_notice_limit, wake_on_check
             FROM routines WHERE id = ANY($1)",
        )
        .bind(routine_ids)
        .fetch_all(&*self.pool)
        .await
        .map_err(|e| anyhow!("load routine execution definitions: {e}"))?;
        Ok(rows.into_iter().map(|row| (row.id.clone(), row)).collect())
    }

    pub(in crate::services::routines) async fn run_spec(&self, run_id: &str) -> Result<Value> {
        let spec: Option<Value> =
            sqlx::query_scalar("SELECT run_spec FROM routine_runs WHERE id = $1")
                .bind(run_id)
                .fetch_one(&*self.pool)
                .await
                .map_err(|e| anyhow!("read routine run {run_id} spec: {e}"))?;
        Ok(spec.unwrap_or_default())
    }

    pub(in crate::services::routines) async fn run_card_details(
        &self,
        claimed: &ClaimedRoutineRun,
    ) -> sqlx::Result<(Option<String>, chrono::DateTime<chrono::Utc>)> {
        sqlx::query_as(concat!(
            "SELECT d.value::jsonb->>'description', rr.started_at FROM routines r",
            display_join!(),
            "JOIN routine_runs rr ON rr.routine_id=r.id WHERE rr.id=$1 AND r.id=$2"
        ))
        .bind(&claimed.run_id)
        .bind(&claimed.routine_id)
        .fetch_one(&*self.pool)
        .await
    }

    pub async fn run_delivery_spec(
        &self,
        run_id: &str,
    ) -> Result<(
        Option<RoutineExecutionMode>,
        bool,
        Option<String>,
        Option<DateTime<Utc>>,
    )> {
        let (spec, late): (Option<Value>, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT run_spec, CASE WHEN run_spec->'scheduled_start'='true'::jsonb
                 AND jsonb_typeof(run_spec->'scheduled_for')='number'
                 AND EXTRACT(EPOCH FROM started_at) - (run_spec->>'scheduled_for')::numeric > 600
             THEN to_timestamp((run_spec->>'scheduled_for')::double precision) END
             FROM routine_runs WHERE id=$1",
        )
        .bind(run_id)
        .fetch_one(self.pool())
        .await?;
        let spec = spec.unwrap_or_default();
        let mode = match &spec["execution_mode"] {
            Value::Null => None,
            raw => Some(
                raw.as_str()
                    .and_then(RoutineExecutionMode::parse)
                    .ok_or_else(|| anyhow!("routine run {run_id} has an invalid execution mode"))?,
            ),
        };
        let post_prompt = match spec["post_prompt"] {
            Value::Null => true,
            Value::Bool(value) => value,
            _ => return Err(anyhow!("routine run {run_id} has an invalid post_prompt")),
        };
        let source_message_url = match &spec["source_message_url"] {
            Value::Null => None,
            Value::String(url) => {
                super::source_message_channel(url)?;
                Some(url.clone())
            }
            _ => {
                return Err(anyhow!(
                    "routine run {run_id} has an invalid source_message_url"
                ));
            }
        };
        Ok((mode, post_prompt, source_message_url, late))
    }

    pub(in crate::services::routines) async fn check_state(&self, id: &str) -> Result<Value> {
        Ok(sqlx::query_scalar(
            "SELECT COALESCE(runner->'$adk','{}'::jsonb) - 'hook' FROM routines WHERE id=$1",
        )
        .bind(id)
        .fetch_one(self.pool())
        .await?)
    }

    pub(in crate::services::routines) fn run_script_flags(
        spec: &Value,
        claimed: &ClaimedRoutineRun,
    ) -> (bool, bool, bool) {
        let wake = spec["wake_on_check"] == true;
        let has_deadline = !spec["expires_at"].is_null();
        if claimed.script_ref.is_empty()
            || spec["execution_mode"] == "headless"
            || super::super::action::retired_target(spec)
            || (wake && spec["scheduled_start"] != true)
        {
            return (false, wake, has_deadline);
        }
        let has_runner = match spec.get("runner") {
            None | Some(Value::Null) => true,
            Some(runner) => RunnerSpec::deserialize(runner).is_ok(),
        };
        (has_runner, wake, has_deadline)
    }
}
