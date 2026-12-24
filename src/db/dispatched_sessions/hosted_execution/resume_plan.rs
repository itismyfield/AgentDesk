//! The approved target and original plan survive replacement of the hosted row's nonce.
use super::*;
use crate::db::dispatched_sessions::provider_session_claim::{
    lock_provider_session, provider_session_bound_elsewhere_pg,
};
use crate::db::session_transcripts::channel_clear_fence_tx;
use crate::domain::provider::ProviderKind;

#[derive(Clone)]
pub(crate) struct Preparation {
    pub clear_generation: i64,
    pub clear_token: Option<uuid::Uuid>,
    pub original: Option<(u64, u64)>,
    pub target: Option<Value>,
    pub pin: Option<Value>,
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub profile: String,
    pub spent: Option<String>,
    pub operator: Option<OperatorResume>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct OperatorTarget {
    pub owner: HostedOwner,
    pub predecessor: String,
    pub source: OperatorSource,
    pub cwd: String,
    pub provider_root: std::path::PathBuf,
    pub profile: String,
    pub clear_generation: i64,
    pub clear_token: Option<uuid::Uuid>,
    pub launch_nonce: Option<String>,
    pub completed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct OperatorSource {
    pub session_id: String,
    pub path: std::path::PathBuf,
    pub dev: u64,
    pub ino: u64,
    pub binding_seq: u64,
    pub binding_nonce: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorResume {
    pub version: i64,
    pub target: OperatorTarget,
}

pub async fn operator_clear_pg(
    pool: &PgPool,
    owner: &HostedOwner,
    row_id: i64,
) -> anyhow::Result<(i64, Option<uuid::Uuid>)> {
    let (mut tx, clear) = channel_clear_fence_tx(pool, &owner.channel_id).await?;
    let token: Option<String> =
        sqlx::query_scalar("SELECT provider_resume_fence->>'token' FROM sessions WHERE id = $1")
            .bind(row_id)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok((
        clear.generation,
        token
            .map(|value| uuid::Uuid::parse_str(&value))
            .transpose()?,
    ))
}

pub async fn operator_profile_pg(
    pool: &PgPool,
    row_id: i64,
    nonce: &str,
) -> sqlx::Result<Option<(String, Option<String>)>> {
    sqlx::query_as(
        "SELECT profile, provider_root FROM hosted_resume_attempt_auth
         WHERE session_id = $1 AND execution_nonce = $2",
    )
    .bind(row_id)
    .bind(nonce)
    .fetch_optional(pool)
    .await
}

pub async fn operator_target_available_pg(
    pool: &PgPool,
    row_id: i64,
    provider: &str,
    native: &str,
) -> sqlx::Result<bool> {
    let provider = ProviderKind::from_str(provider);
    provider_session_bound_elsewhere_pg(pool, Some(row_id), provider.as_ref(), native)
        .await
        .map(|bound| !bound)
}

pub async fn rebind_recorded_pg(
    pool: &PgPool,
    row_id: i64,
    execution: &HostedExecution,
    (clear_generation, clear_token): (i64, Option<uuid::Uuid>),
    (cwd, native): (&str, &str),
) -> anyhow::Result<bool> {
    let (mut tx, clear) = channel_clear_fence_tx(pool, &execution.owner.channel_id).await?;
    if clear.generation != clear_generation {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE sessions s SET cwd = $3, claude_session_id = $4, raw_provider_session_id = $4,
             claude_session_id_recorded_at = NOW()
         WHERE s.id = $1 AND s.hosted_execution = $2 AND s.active_dispatch_id IS NULL
           AND (s.provider_resume_fence->>'token') IS NOT DISTINCT FROM $5
           AND NOT EXISTS (
                SELECT 1 FROM sessions other WHERE other.id <> s.id AND other.provider = $6
                  AND ($4 = other.claude_session_id OR $4 = other.raw_provider_session_id))",
    )
    .bind(row_id)
    .bind(serde_json::to_value(execution)?)
    .bind(cwd)
    .bind(native)
    .bind(clear_token.map(|token| token.to_string()))
    .bind(&execution.owner.provider)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(updated.rows_affected() == 1)
}

pub async fn save_operator_target_pg(
    pool: &PgPool,
    row_id: i64,
    execution: &HostedExecution,
    target: &OperatorTarget,
) -> anyhow::Result<bool> {
    if execution.owner != target.owner || execution.execution_nonce != target.predecessor {
        return Ok(false);
    }
    let mut retired = execution.clone();
    retired.state = HostedState::Retired;
    let (mut tx, clear) = channel_clear_fence_tx(pool, &target.owner.channel_id).await?;
    if clear.generation != target.clear_generation {
        return Ok(false);
    }
    let provider = ProviderKind::from_str(&target.owner.provider);
    let native = &target.source.session_id;
    lock_provider_session(&mut tx, native).await?;
    if provider_session_bound_elsewhere_pg(&mut *tx, Some(row_id), provider.as_ref(), native)
        .await?
    {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE sessions s SET status = 'disconnected', cwd = $3,
             claude_session_id = $4, raw_provider_session_id = $4,
             claude_session_id_recorded_at = NOW(), raw_provider_transcript_len_watermark = 0,
             raw_provider_transcript_watermark_session_id = NULL,
             raw_provider_transcript_growth_proven = FALSE
         WHERE s.id = $1 AND s.hosted_execution = $2 AND s.active_dispatch_id IS NULL
           AND (s.provider_resume_fence->>'token') IS NOT DISTINCT FROM $5",
    )
    .bind(row_id)
    .bind(serde_json::to_value(retired)?)
    .bind(&target.cwd)
    .bind(&target.source.session_id)
    .bind(target.clear_token.map(|token| token.to_string()))
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Ok(false);
    }
    sqlx::query("INSERT INTO hosted_resume_targets(session_id, evidence) VALUES ($1, $2)")
        .bind(row_id)
        .bind(serde_json::json!({"operator_resume": target}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn load_operator_target_pg(
    pool: &PgPool,
    observed: &HostedObservation,
) -> anyhow::Result<Option<OperatorResume>> {
    let HostedRecord::Known(record) = &observed.record else {
        return Ok(None);
    };
    if record.state != HostedState::Retired {
        return Ok(None);
    }
    let (mut tx, clear) = channel_clear_fence_tx(pool, &record.owner.channel_id).await?;
    type OperatorRow = (i64, Value, Option<String>, Option<String>, Option<String>);
    let latest: Option<OperatorRow> = sqlx::query_as(
        "SELECT t.target_version, t.evidence->'operator_resume', s.provider_resume_fence->>'token',
                s.claude_session_id, s.cwd
         FROM sessions s JOIN hosted_resume_targets t ON t.session_id = s.id
         WHERE s.id = $1 AND t.evidence ? 'operator_resume'
         ORDER BY t.target_version DESC LIMIT 1",
    )
    .bind(observed.session_id)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    let Some((version, evidence, token, session, cwd)) = latest else {
        return Ok(None);
    };
    let target: OperatorTarget = serde_json::from_value(evidence)?;
    if target.completed
        || target.clear_generation != clear.generation
        || target.clear_token.map(|token| token.to_string()) != token
    {
        return Ok(None);
    }
    if target.owner != record.owner
        || (target.predecessor != record.execution_nonce
            && target.launch_nonce.as_deref() != Some(&record.execution_nonce))
        || session.as_deref() != Some(&target.source.session_id)
        || cwd.as_deref() != Some(&target.cwd)
    {
        anyhow::bail!("operator resume target no longer matches the retired selection");
    }
    Ok(Some(OperatorResume { version, target }))
}

async fn start_operator_pg(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    pinned: &OperatorResume,
    next: &HostedExecution,
    native: &str,
    root: Option<&str>,
) -> anyhow::Result<bool> {
    let target = &pinned.target;
    if target.owner != next.owner
        || target.source.session_id != native
        || target.provider_root.to_str() != root
        || target.completed
    {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE hosted_resume_targets
         SET evidence = jsonb_set(evidence, '{operator_resume,launch_nonce}', to_jsonb($4::text))
         WHERE session_id = $1 AND target_version = $2 AND evidence->'operator_resume' = $3
           AND target_version = (SELECT MAX(target_version) FROM hosted_resume_targets
               WHERE session_id = $1 AND evidence ? 'operator_resume')
           AND EXISTS (SELECT 1 FROM sessions WHERE id = $1 AND cwd = $5
                       AND claude_session_id = $6 AND raw_provider_session_id = $6)",
    )
    .bind(id)
    .bind(pinned.version)
    .bind(serde_json::to_value(target)?)
    .bind(&next.execution_nonce)
    .bind(&target.cwd)
    .bind(native)
    .execute(&mut **tx)
    .await?;
    Ok(updated.rows_affected() == 1)
}

pub(super) async fn complete_operator_bind_pg(
    tx: &mut Transaction<'_, Postgres>,
    id: i64,
    nonce: &str,
    generation: i64,
    source: Option<BoundSource<'_>>,
) -> sqlx::Result<bool> {
    let source = source.and_then(|(session, path, (dev, ino))| {
        Some(serde_json::json!({"session_id": session, "path": path.to_str()?, "dev": dev, "ino": ino}))
    });
    sqlx::query_scalar(
        "WITH selected AS (
             SELECT target_version, evidence->'operator_resume' AS target
             FROM hosted_resume_targets WHERE session_id = $1
               AND evidence#>>'{operator_resume,launch_nonce}' = $2
         ), completed AS (
             UPDATE hosted_resume_targets t
             SET evidence = jsonb_set(t.evidence, '{operator_resume,completed}', 'true')
             FROM selected b, sessions s, hosted_resume_attempt_auth a
             WHERE t.session_id = $1 AND t.target_version = b.target_version AND s.id = $1
               AND a.session_id = $1 AND a.execution_nonce = $2
               AND s.hosted_execution->>'state' = 'bound'
               AND s.hosted_execution->>'execution_nonce' = $2
               AND s.hosted_execution->'owner' = b.target->'owner'
               AND b.target->'completed' = 'false'::jsonb
               AND b.target->'clear_generation' = to_jsonb($3::bigint)
               AND b.target->'source' @> $4::jsonb
               AND a.native_session_id = $4::jsonb->>'session_id'
               AND a.profile = b.target->>'profile' AND a.provider_root = b.target->>'provider_root'
               AND ((s.provider_resume_fence IS NULL AND b.target->'clear_token' = 'null'::jsonb)
                 OR (s.provider_resume_fence->>'cause' = 'user_clear'
                     AND s.provider_resume_fence->>'token' = b.target->>'clear_token'))
               AND (SELECT COUNT(*) FROM selected) = 1
               AND t.target_version = (SELECT MAX(target_version) FROM hosted_resume_targets
                   WHERE session_id = $1 AND evidence ? 'operator_resume')
             RETURNING s.provider_resume_fence->>'token' AS token
         ), released AS (
             UPDATE sessions s SET provider_resume_fence = NULL FROM completed c
             WHERE s.id = $1 AND c.token IS NOT NULL AND s.provider_resume_fence->>'token' = c.token
               AND s.hosted_execution->>'execution_nonce' = $2
             RETURNING s.id
         )
         SELECT NOT EXISTS (SELECT 1 FROM selected)
            OR EXISTS (SELECT 1 FROM completed WHERE token IS NULL)
            OR EXISTS (SELECT 1 FROM released)",
    )
    .bind(id)
    .bind(nonce)
    .bind(generation)
    .bind(source)
    .fetch_one(&mut **tx)
    .await
}

pub async fn load_target_pg(pool: &PgPool, id: i64) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT evidence || jsonb_build_object('target_version', target_version) FROM hosted_resume_targets WHERE session_id = $1 AND NOT (evidence ? 'operator_resume') ORDER BY target_version DESC LIMIT 1")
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

/// Whether the owner's channel was cleared at or after `at`.
pub(crate) async fn cleared_since_pg(
    pool: &PgPool,
    owner: &HostedOwner,
    at: chrono::DateTime<chrono::Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM channel_session_clear_boundaries
                        WHERE channel_id = $1 AND cleared_at >= $2)",
    )
    .bind(&owner.channel_id)
    .bind(at)
    .fetch_one(pool)
    .await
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
    if let Some(operator) = &plan.operator
        && (!resume || !start_operator_pg(&mut tx, id, operator, &next, native, root).await?)
    {
        return Ok(HostedCasOutcome::Stale);
    }
    let version: Option<i64> = if let Some(evidence) = &plan.target {
        sqlx::query_scalar(
            "WITH latest AS (SELECT target_version, evidence FROM hosted_resume_targets WHERE session_id = $1 AND NOT (evidence ? 'operator_resume') ORDER BY target_version DESC LIMIT 1),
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
    sqlx::query_as("SELECT a.native_session_id, a.profile
                    FROM hosted_resume_attempt_auth a JOIN sessions s ON s.id = a.session_id
                    WHERE a.session_id = $1 AND a.execution_nonce = $2
                      AND s.hosted_execution->>'execution_nonce' = $2 AND s.hosted_execution->>'state' = 'bound'")
        .bind(id).bind(nonce).fetch_optional(pool).await
}
