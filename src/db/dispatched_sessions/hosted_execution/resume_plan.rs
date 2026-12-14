//! The approved target and original plan survive replacement of the hosted row's nonce.
use super::*;
use crate::db::session_transcripts::channel_clear_fence_tx;

pub(crate) struct Preparation {
    pub clear_generation: i64,
    pub clear_token: Option<uuid::Uuid>,
    pub original: Option<(u64, u64)>,
    pub target: Option<Value>,
    pub pin: Option<Value>,
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub profile: String,
    pub spent: Option<String>,
}

pub async fn load_target_pg(pool: &PgPool, id: i64) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT evidence || jsonb_build_object('target_version', target_version) FROM hosted_resume_targets WHERE session_id = $1 ORDER BY target_version DESC LIMIT 1")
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
    let spent = matches!(&observed.record, HostedRecord::Known(old) if Some(&old.execution_nonce) == plan.spent.as_ref());
    let next = plan_install(&observed.record, next).map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let (mut tx, clear) = channel_clear_fence_tx(pool, &next.owner.channel_id).await?;
    let token_matches = sqlx::query_scalar::<_, bool>(
        "SELECT (provider_resume_fence->>'token') IS NOT DISTINCT FROM $2 FROM sessions WHERE id = $1 FOR UPDATE",
    ).bind(id).bind(plan.clear_token.map(|token| token.to_string())).fetch_optional(&mut *tx).await?;
    if clear.generation != plan.clear_generation
        || token_matches != Some(true)
        || compare_and_set_pg(&mut *tx, observed, &next, None)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?
            != HostedCasOutcome::Written
    {
        return Ok(HostedCasOutcome::Stale);
    }
    let version: Option<i64> = if let Some(evidence) = &plan.target {
        sqlx::query_scalar(
            "WITH latest AS (SELECT target_version, evidence FROM hosted_resume_targets WHERE session_id = $1 ORDER BY target_version DESC LIMIT 1),
             saved AS (INSERT INTO hosted_resume_targets (session_id, evidence)
                SELECT $1, $2 WHERE NOT EXISTS (SELECT 1 FROM latest WHERE evidence = $2) RETURNING target_version)
             SELECT target_version FROM saved UNION ALL SELECT target_version FROM latest WHERE evidence = $2",
        ).bind(id).bind(evidence).fetch_optional(&mut *tx).await?
    } else {
        None
    };
    if let Some((ticket, generation)) = plan.original {
        let saved = sqlx::query(
            "INSERT INTO hosted_resume_plans AS p (session_id, original_ticket, original_generation, clear_generation, target_version, next_mode, deadline, resume_remaining)
             VALUES ($1, $2, $3, $4, $5, $6, $7, CASE WHEN $12 THEN 1 ELSE 2 END)
             ON CONFLICT (session_id, original_ticket, original_generation) DO UPDATE
             SET resume_remaining = CASE WHEN $12 THEN GREATEST(p.resume_remaining - 1, 0) ELSE 2 END,
                 target_version = CASE WHEN EXCLUDED.next_mode = 'fresh' THEN NULL ELSE COALESCE(EXCLUDED.target_version, p.target_version) END,
                 next_mode = EXCLUDED.next_mode
             WHERE p.clear_generation = EXCLUDED.clear_generation
               AND ((p.next_mode = 'resume' AND EXCLUDED.next_mode = 'fresh') OR p.next_mode = EXCLUDED.next_mode
               AND (p.target_version IS NOT DISTINCT FROM EXCLUDED.target_version OR
                    (p.next_mode = 'resume' AND EXISTS (SELECT 1 FROM hosted_resume_targets t
                     WHERE t.session_id = $1 AND t.target_version = p.target_version
                       AND (EXCLUDED.target_version > t.target_version OR
                            (EXCLUDED.target_version IS NULL AND t.evidence @> $8::jsonb))
                       AND t.evidence#>>'{source,session_id}' = $9 AND t.evidence->>'profile' = $10
                       AND (t.evidence->>'provider_root') IS NOT DISTINCT FROM $11))))",
        ).bind(id).bind(ticket.to_string()).bind(generation.to_string()).bind(plan.clear_generation)
            .bind(version).bind(if resume { "resume" } else { "fresh" })
            .bind(plan.deadline).bind(&plan.pin).bind(native).bind(&plan.profile).bind(root).bind(spent).execute(&mut *tx).await?;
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
