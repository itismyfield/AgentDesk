use super::*;
use crate::utils::auth::constant_time_token_eq;
use sha2::{Digest, Sha256};

pub enum HookClaim {
    Claimed(Box<ClaimedRoutineRun>),
    Duplicate,
    Busy,
    NotFound,
}

pub fn hook_token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token))
}

impl RoutineStore {
    pub async fn claim_hook_run(&self, id: &str, token: &str, key: &str) -> Result<HookClaim> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "SELECT id, agent_id, fallback_agent_id, max_retries,
                    COALESCE(script_ref, '') AS script_ref, name,
                    execution_strategy, checkpoint, discord_thread_id, timeout_secs, runner, in_flight_run_id, expires_at
             FROM routines WHERE id = $1 AND status = 'enabled' AND NOT wake_on_check
             AND (expires_at IS NULL OR expires_at > clock_timestamp()) FOR UPDATE",
        )
        .bind(id).fetch_optional(&mut *tx).await?;
        let Some(row) = row else {
            return Ok(HookClaim::NotFound);
        };
        if let Some(deadline) = row.try_get::<Option<DateTime<Utc>>, _>("expires_at")?
            && sqlx::query_scalar::<_, bool>("SELECT clock_timestamp() >= $1")
                .bind(deadline)
                .fetch_one(&mut *tx)
                .await?
        {
            return Ok(HookClaim::NotFound);
        }
        let mut runner: Value = row
            .try_get::<Option<Value>, _>("runner")?
            .unwrap_or_default();
        let Some(hook) = runner.pointer_mut("/$adk/hook") else {
            return Ok(HookClaim::NotFound);
        };
        if !hook["tokenSha256"]
            .as_str()
            .is_some_and(|hash| constant_time_token_eq(hash, &hook_token_hash(token)))
        {
            return Ok(HookClaim::NotFound);
        }
        let seen = hook["seen"]
            .as_array_mut()
            .ok_or_else(|| anyhow!("invalid routine hook state"))?;
        if seen.iter().any(|value| value.as_str() == Some(key)) {
            return Ok(HookClaim::Duplicate);
        }
        if row
            .try_get::<Option<String>, _>("in_flight_run_id")?
            .is_some()
        {
            return Ok(HookClaim::Busy);
        }

        seen.push(json!(key));
        seen.drain(..seen.len().saturating_sub(64));
        sqlx::query("UPDATE routines SET runner = $2 WHERE id = $1")
            .bind(id)
            .bind(runner)
            .execute(&mut *tx)
            .await?;
        let claimed =
            Self::insert_running_run(&mut tx, sqlx::FromRow::from_row(&row)?, true).await?;
        tx.commit().await?;
        Ok(HookClaim::Claimed(Box::new(claimed)))
    }
}
