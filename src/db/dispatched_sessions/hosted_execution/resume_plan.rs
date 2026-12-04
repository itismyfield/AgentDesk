//! The approved target and original plan survive replacement of the hosted row's nonce.
use super::*;
use crate::db::session_transcripts::channel_clear_fence_tx;

pub(crate) struct Preparation {
    pub clear_generation: i64,
    pub clear_token: Option<uuid::Uuid>,
    pub original: Option<(u64, u64)>,
    pub target: Option<(i64, Value)>,
    pub binding_version: Option<i64>,
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub profile: String,
}

pub async fn load_target_pg(pool: &PgPool, id: i64) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT evidence FROM hosted_resume_targets WHERE session_id = $1 ORDER BY binding_version DESC LIMIT 1")
        .bind(id).fetch_optional(pool).await
}

pub async fn load_plan_pg(
    pool: &PgPool,
    id: i64,
    (ticket, generation): (u64, u64),
) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT to_jsonb(p) FROM hosted_resume_plans p WHERE session_id = $1 AND original_ticket = $2 AND original_generation = $3")
        .bind(id).bind(ticket.to_string()).bind(generation.to_string()).fetch_optional(pool).await
}

pub(crate) async fn clear_generation_pg(pool: &PgPool, owner: &HostedOwner) -> anyhow::Result<i64> {
    let (tx, clear) = channel_clear_fence_tx(pool, &owner.channel_id).await?;
    tx.commit().await?;
    Ok(clear.generation)
}

pub(crate) async fn install_pg(
    pool: &PgPool,
    observed: &HostedObservation,
    next: HostedExecution,
    plan: &Preparation,
    native: &str,
    root: Option<&str>,
    resume: bool,
) -> anyhow::Result<HostedCasOutcome> {
    let id = observed.session_id;
    if matches!(&observed.record, HostedRecord::Known(old) if old.owner != next.owner) {
        return Ok(HostedCasOutcome::Stale);
    }
    let next = plan_install(&observed.record, next).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (mut tx, clear) = channel_clear_fence_tx(pool, &next.owner.channel_id).await?;
    let token_matches = sqlx::query_scalar::<_, bool>(
        "SELECT (provider_resume_fence->>'token') IS NOT DISTINCT FROM $2 FROM sessions WHERE id = $1 FOR UPDATE",
    ).bind(id).bind(plan.clear_token.map(|token| token.to_string())).fetch_optional(&mut *tx).await?;
    if clear.generation != plan.clear_generation
        || token_matches != Some(true)
        || compare_and_set_pg(&mut *tx, observed, &next)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?
            != HostedCasOutcome::Written
    {
        return Ok(HostedCasOutcome::Stale);
    }
    if let Some((version, evidence)) = &plan.target {
        let saved = sqlx::query(
            "INSERT INTO hosted_resume_targets SELECT $1, $2, $3
             WHERE NOT EXISTS (SELECT 1 FROM hosted_resume_targets WHERE session_id = $1 AND binding_version > $2)
             ON CONFLICT (session_id, binding_version) DO UPDATE SET evidence = EXCLUDED.evidence
             WHERE hosted_resume_targets.evidence - 'reboot_handoff' = EXCLUDED.evidence - 'reboot_handoff'",
        ).bind(id).bind(version).bind(evidence).execute(&mut *tx).await?;
        if saved.rows_affected() != 1 {
            return Ok(HostedCasOutcome::Stale);
        }
    }
    if let Some((ticket, generation)) = plan.original {
        let saved = sqlx::query(
            "INSERT INTO hosted_resume_plans (session_id, original_ticket, original_generation, clear_generation, target_version, next_mode, deadline)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (session_id, original_ticket, original_generation) DO UPDATE SET deadline = hosted_resume_plans.deadline
             WHERE hosted_resume_plans.clear_generation = EXCLUDED.clear_generation
               AND hosted_resume_plans.next_mode = EXCLUDED.next_mode
               AND (hosted_resume_plans.target_version IS NOT DISTINCT FROM EXCLUDED.target_version
                 OR (EXCLUDED.target_version IS NULL AND EXCLUDED.next_mode = 'resume' AND EXISTS (
                    SELECT 1 FROM hosted_resume_targets target
                    WHERE target.session_id = $1 AND target.binding_version = $8
                      AND target.binding_version = hosted_resume_plans.target_version
                      AND target.evidence->>'profile' = $9 AND (target.evidence->>'provider_root') IS NOT DISTINCT FROM $10)))",
        ).bind(id).bind(ticket.to_string()).bind(generation.to_string()).bind(plan.clear_generation)
            .bind(plan.target.as_ref().map(|(version, _)| *version)).bind(if resume { "resume" } else { "fresh" })
            .bind(plan.deadline).bind(plan.binding_version).bind(&plan.profile).bind(root).execute(&mut *tx).await?;
        if saved.rows_affected() != 1 {
            return Ok(HostedCasOutcome::Stale);
        }
    }
    sqlx::query("INSERT INTO hosted_resume_attempt_auth VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(&next.execution_nonce)
        .bind(native)
        .bind(&plan.profile)
        .bind(root)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(HostedCasOutcome::Written)
}

pub(crate) async fn bound_auth_pg(
    pool: &PgPool,
    id: i64,
    nonce: &str,
) -> sqlx::Result<Option<(String, String)>> {
    sqlx::query_as("SELECT a.native_session_id, a.profile FROM hosted_resume_attempt_auth a JOIN sessions s ON s.id = a.session_id
                     WHERE a.session_id = $1 AND a.execution_nonce = $2
                     AND s.hosted_execution->>'execution_nonce' = $2 AND s.hosted_execution->>'state' = 'bound'")
        .bind(id).bind(nonce).fetch_optional(pool).await
}
