use super::*;
use crate::services::routines::{action::checkpoint, check_window};

impl RoutineStore {
    pub(in crate::services::routines) async fn record_conditional(
        &self,
        run: &ClaimedRoutineRun,
        failures: Option<u64>,
        hash: Option<&str>,
        once: bool,
        expires_at: Option<DateTime<Utc>>,
        gate: Option<Value>,
    ) -> Result<Option<&'static str>> {
        let mut tx = self.pool.begin().await?;
        let previous: Option<Option<Value>> = sqlx::query_scalar(
            "SELECT r.checkpoint FROM routines r JOIN routine_runs rr ON rr.id = r.in_flight_run_id
             WHERE r.id = $1 AND rr.id = $2 AND rr.status = 'running' FOR UPDATE OF rr, r",
        )
        .bind(&run.routine_id)
        .bind(&run.run_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(previous) = previous else {
            return Ok(Some("claim_lost"));
        };
        if expires_at.is_some_and(|end| check_window::now() >= end) {
            return Ok(Some("expired"));
        }
        let mut state = checkpoint::engine_state(previous.as_ref());
        if state.get("once_completed").and_then(Value::as_bool) == Some(true) {
            return Ok(Some("once_completed"));
        }
        if let Some(hash) = hash {
            let hashes = state.entry("detection_hashes").or_insert_with(|| json!([]));
            let hashes = hashes
                .as_array_mut()
                .ok_or_else(|| anyhow!("invalid detection hash state"))?;
            if hashes.iter().any(|value| value == hash) {
                return Ok(Some("duplicate_detection"));
            }
            hashes.push(json!(hash));
        }
        if let Some(failures) = failures {
            if failures == 0 {
                state.remove("check_failures");
            } else {
                state.insert("check_failures".into(), json!(failures));
            }
        }
        if once {
            state.insert("once_completed".into(), json!(true));
        }
        if failures.is_some() || hash.is_some() || once {
            let payload = previous.and_then(checkpoint::script_checkpoint);
            let checkpoint = if state.is_empty() {
                payload
            } else {
                Some(checkpoint::with_engine_state(payload, state))
            };
            sqlx::query(
                "UPDATE routines SET checkpoint = $2,
                   status = CASE WHEN $3 THEN 'paused' ELSE status END,
                   pause_reason = CASE WHEN $3 THEN 'once_completed' ELSE pause_reason END,
                   updated_at = NOW() WHERE id = $1",
            )
            .bind(&run.routine_id)
            .bind(checkpoint)
            .bind(once)
            .execute(&mut *tx)
            .await?;
        }

        if hash.is_some() || once || expires_at.is_some() || gate.is_some() {
            let policy = json!({"retry_after_start": false, "conditional_expires_at": expires_at, "gate": gate});
            sqlx::query("UPDATE routine_runs SET run_spec = run_spec || $2 WHERE id = $1")
                .bind(&run.run_id)
                .bind(policy)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(None)
    }

    pub(in crate::services::routines) async fn conditional_expired(
        &self,
        run_id: &str,
    ) -> Result<bool> {
        let expiry: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT (run_spec->>'conditional_expires_at')::timestamptz FROM routine_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await?
        .flatten();
        Ok(expiry.is_some_and(|end| check_window::now() >= end))
    }
}
