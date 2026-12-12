use super::*;
use crate::services::routines::action::checkpoint;

impl RoutineStore {
    pub(in crate::services::routines) async fn reserve_conditional(
        &self,
        run_id: &str,
        policy: Value,
    ) -> Result<bool> {
        let updated = sqlx::query(
            "UPDATE routine_runs rr SET run_spec = rr.run_spec || $2::jsonb
             FROM routines r WHERE rr.id = $1 AND rr.status = 'running'
               AND r.in_flight_run_id = rr.id AND r.id = rr.routine_id
               AND r.checkpoint#>>'{$adk,once_completed}' IS DISTINCT FROM 'true'
               AND (r.checkpoint#>'{$adk,detection_hashes}' ? ($2->>'conditional_hash')) IS NOT TRUE
               AND NOT EXISTS (
                   SELECT 1 FROM routine_runs prior WHERE prior.routine_id = r.id
                     AND prior.result_json->>'status' = 'completion_unconfirmed'
                     AND prior.result_json->>'start_confirmed' IS DISTINCT FROM 'true'
                     AND NOT (prior.result_json ? 'late_completion')
                     AND (prior.run_spec->>'conditional_once' = 'true'
                          OR prior.run_spec->>'conditional_hash' = $2->>'conditional_hash'))",
        )
        .bind(run_id)
        .bind(policy)
        .execute(&*self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub(in crate::services::routines) async fn settle_conditional(
        &self,
        run_id: &str,
        turn_id: Option<&str>,
        failures: Option<u64>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        Self::apply_conditional(&mut tx, run_id, turn_id, failures).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn apply_conditional(
        tx: &mut Transaction<'_, Postgres>,
        run_id: &str,
        turn_id: Option<&str>,
        failures: Option<u64>,
    ) -> Result<()> {
        let row: Option<(String, Option<Value>, Value)> = sqlx::query_as(
            "SELECT r.id, r.checkpoint, rr.run_spec FROM routines r JOIN routine_runs rr ON rr.routine_id = r.id
             WHERE rr.id = $1 AND rr.turn_id IS NOT DISTINCT FROM $2
               AND ((rr.status = 'running' AND rr.id = r.in_flight_run_id)
                    OR ($2 IS NOT NULL AND rr.status IN ('failed','interrupted','succeeded')
                        AND rr.result_json->>'status' IN ('completion_unconfirmed','completed','provider_error','turn_failed')))
               AND ($2 IS NULL OR rr.run_spec->>'conditional_hash' IS NOT NULL
                    OR rr.run_spec->>'conditional_once' = 'true') FOR UPDATE OF rr, r",
        ).bind(run_id).bind(turn_id).fetch_optional(&mut **tx).await?;
        let Some((routine_id, previous, spec)) = row else {
            return Ok(());
        };
        if turn_id.is_some() {
            sqlx::query(r#"UPDATE routine_runs SET
                attempts = CASE WHEN result_json->>'status'='start_pending'
                    THEN jsonb_set(attempts,'{-1,event}','"started"') ELSE attempts END,
                result_json = CASE WHEN status='running' THEN jsonb_set(result_json,'{status}','"started"')
                    ELSE jsonb_set(result_json,'{start_confirmed}','true') END
                WHERE id=$1 AND result_json->>'status' IN ('start_pending','completion_unconfirmed')"#)
                .bind(run_id).execute(&mut **tx).await?;
        }
        let mut state = checkpoint::engine_state(previous.as_ref());
        if let Some(hash) = spec["conditional_hash"].as_str() {
            let hashes = state
                .entry("detection_hashes")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| anyhow!("invalid detection hash state"))?;
            if !hashes.iter().any(|value| value == hash) {
                hashes.push(json!(hash));
            }
        }
        let once = spec["conditional_once"] == true;
        if once {
            state.insert("once_completed".into(), json!(true));
        }
        match failures {
            Some(0) => state.remove("check_failures"),
            Some(count) => state.insert("check_failures".into(), json!(count)),
            None => None,
        };
        let payload = previous.and_then(checkpoint::script_checkpoint);
        let checkpoint = checkpoint::with_engine_state(payload, state);
        sqlx::query(
            "UPDATE routines SET checkpoint = $2,
               status = CASE WHEN $3 AND status <> 'detached' THEN 'paused' ELSE status END,
               pause_reason = CASE WHEN $3 AND status <> 'detached' THEN 'once_completed' ELSE pause_reason END,
               updated_at = NOW() WHERE id = $1",
        )
        .bind(routine_id)
        .bind(checkpoint)
        .bind(once)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}
