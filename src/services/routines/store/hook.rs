use super::*;
use crate::utils::auth::constant_time_token_eq;
use sha2::{Digest, Sha256};
use sqlx::Row;

pub enum HookClaim {
    Claimed(Box<ClaimedRoutineRun>),
    Duplicate,
    Busy,
    NotFound,
}

pub fn hook_token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token))
}

#[derive(sqlx::FromRow)]
pub struct RunPlacement {
    pub agent_id: Option<String>,
    pub execution_mode: Option<String>,
    #[sqlx(flatten)]
    pub choice: ProviderChoice,
    pub wake_on_check: bool,
    #[sqlx(skip)]
    pub request: RunRequest,
    token_hash: Option<String>,
}

impl RoutineStore {
    pub async fn run_placement(
        &self,
        id: &str,
        token: Option<&str>,
    ) -> Result<Option<RunPlacement>> {
        let row: Option<RunPlacement> = sqlx::query_as(
            "SELECT agent_id, execution_mode, provider, model, wake_on_check, runner #>> '{$adk,hook,tokenSha256}' AS token_hash
             FROM routines WHERE id = $1 AND (NOT $2 OR (status = 'enabled' AND NOT wake_on_check
             AND (expires_at IS NULL OR expires_at > clock_timestamp())))"
        ).bind(id).bind(token.is_some()).fetch_optional(self.pool()).await?;
        Ok(row.filter(|row| {
            token.is_none_or(|token| {
                row.token_hash
                    .as_deref()
                    .is_some_and(|hash| constant_time_token_eq(hash, &hook_token_hash(token)))
            })
        }))
    }

    pub async fn claim_hook_run(
        &self,
        id: &str,
        token: &str,
        key: &str,
        placement: &RunPlacement,
    ) -> Result<HookClaim> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(concat!(
            claim_select!(), ", runner, in_flight_run_id FROM routines r", display_join!(),
            "WHERE id = $1 AND agent_id IS NOT DISTINCT FROM $2 AND execution_mode IS NOT DISTINCT FROM $3 AND provider IS NOT DISTINCT FROM $4 AND status = 'enabled' AND NOT wake_on_check
             AND (r.expires_at IS NULL OR r.expires_at > clock_timestamp()) FOR UPDATE OF r"
        ))
        .bind(id).bind(&placement.agent_id).bind(&placement.execution_mode).bind(&placement.choice.provider).fetch_optional(&mut *tx).await?;
        let Some(row) = row else {
            return Ok(HookClaim::NotFound);
        };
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
        self.admit_request(&mut tx, id, &RunRequest::Automatic)
            .await?;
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
