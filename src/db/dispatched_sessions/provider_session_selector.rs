use sqlx::PgPool;

use super::provider_session_claim::{lock_provider_session, provider_session_bound_elsewhere_pg};
use crate::domain::provider::ProviderKind;

#[derive(sqlx::FromRow)]
pub struct ProviderSessionIds {
    pub channel_id: Option<String>,
    pub discord_token_hash: Option<String>,
    pub instance_id: Option<String>,
    pub resolved_session_key: String,
    pub claude_session_id: Option<String>,
    pub raw_provider_session_id: Option<String>,
    pub cwd: Option<String>,
    pub cache_entry_age_secs: Option<i64>,
    pub raw_provider_transcript_len_watermark: Option<i64>,
    pub raw_provider_transcript_watermark_session_id: Option<String>,
    pub raw_provider_transcript_growth_proven: bool,
}

macro_rules! selector_query {
    ($predicate:literal) => {
        concat!(
            "SELECT session_key AS resolved_session_key, channel_id, discord_token_hash, instance_id, claude_session_id,
                    raw_provider_session_id, cwd,
                    EXTRACT(EPOCH FROM (NOW() - COALESCE(claude_session_id_recorded_at, created_at)))::BIGINT
                        AS cache_entry_age_secs,
                    raw_provider_transcript_len_watermark, raw_provider_transcript_watermark_session_id,
                    raw_provider_transcript_growth_proven
             FROM sessions WHERE ",
            $predicate
        )
    };
}

pub async fn load_provider_session_ids_pg(
    pool: &PgPool,
    session_key: &str,
    provider: Option<&str>,
) -> Result<Option<ProviderSessionIds>, String> {
    let Some(session_key) =
        super::resolve_session_locator_pg(pool, session_key, "provider-session").await?
    else {
        return Ok(None);
    };
    sqlx::query_as(selector_query!(
        "session_key = $1 AND ($2::text IS NULL OR provider = $2)"
    ))
    .bind(session_key)
    .bind(provider)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())
}

pub(super) async fn load_for_hosted_execution_pg(
    pool: &PgPool,
    row_id: i64,
    hosted_execution: &serde_json::Value,
    owner: &super::hosted_execution::HostedOwner,
) -> Result<Option<ProviderSessionIds>, String> {
    sqlx::query_as(selector_query!(
        "id = $1 AND hosted_execution = $2 AND provider = $3
         AND identity_kind = 'discord_channel' AND discord_token_hash = $4 AND channel_id = $5"
    ))
    .bind(row_id)
    .bind(hosted_execution)
    .bind(&owner.provider)
    .bind(&owner.discord_token_hash)
    .bind(&owner.channel_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())
}

pub fn exclusive_provider_session(provider: Option<&ProviderKind>) -> bool {
    matches!(provider, Some(ProviderKind::Claude | ProviderKind::Codex))
}

pub async fn rebind_session_provider_by_id_pg(
    pool: &PgPool,
    session_id: i64,
    target_cwd: &str,
    target_session_id: &str,
    provider: Option<&ProviderKind>,
) -> Result<Option<u64>, String> {
    let failed = |error: sqlx::Error| format!("rebind session #{session_id} provider: {error}");
    let mut tx = pool
        .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
        .await
        .map_err(failed)?;
    lock_provider_session(&mut tx, target_session_id)
        .await
        .map_err(failed)?;
    if exclusive_provider_session(provider)
        && provider_session_bound_elsewhere_pg(
            &mut *tx,
            Some(session_id),
            provider,
            target_session_id,
        )
        .await
        .map_err(failed)?
    {
        return Ok(None);
    }
    let result = sqlx::query(
        "UPDATE sessions
         SET cwd = $2,
             claude_session_id = $3,
             raw_provider_session_id = $3,
             claude_session_id_recorded_at = CASE
               WHEN claude_session_id IS DISTINCT FROM $3 THEN NOW()
               ELSE COALESCE(claude_session_id_recorded_at, NOW())
             END
         WHERE id = $1 AND hosted_execution -> 'ownership' IS NULL",
    )
    .bind(session_id)
    .bind(target_cwd)
    .bind(target_session_id)
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    tx.commit().await.map_err(failed)?;
    Ok(Some(result.rows_affected()))
}

#[derive(sqlx::FromRow)]
pub struct SelectorClear {
    pub cleared_id: i64,
    pub identity_kind: Option<String>,
    pub provider: String,
    pub channel: Option<String>,
    pub token: Option<String>,
    pub shared: Option<String>,
    pub raw: Option<String>,
}
