use sqlx::PgPool;

#[derive(sqlx::FromRow)]
pub struct ProviderSessionIds {
    pub channel_id: Option<String>,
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
            "SELECT session_key AS resolved_session_key, channel_id, instance_id, claude_session_id,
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

#[derive(sqlx::FromRow)]
pub struct SelectorClear {
    pub identity_kind: Option<String>,
    pub provider: String,
    pub channel: Option<String>,
    pub token: Option<String>,
    pub shared: Option<String>,
    pub raw: Option<String>,
}

pub async fn clear_session_id_by_key_pg(
    pool: &PgPool,
    session_key: &str,
    close_row: bool,
) -> Result<u64, String> {
    let (tx, cleared) = begin_selector_clear(pool, session_key, close_row).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(u64::from(cleared.is_some()))
}

pub async fn begin_selector_save<'a>(
    pool: &'a PgPool,
    key: &str,
    provider: &str,
    token_hash: &str,
    channel: &str,
    selector: &str,
    raw: Option<&str>,
) -> Result<sqlx::Transaction<'a, sqlx::Postgres>, String> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind, begin_hook_session_pg,
    };
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id: channel,
    };
    let params = super::HookSessionUpsert {
        session_key: key,
        provider,
        status: crate::db::session_status::normalize_incoming_session_status(None),
        channel_id: Some(channel),
        claude_session_id: Some(selector),
        raw_provider_session_id: raw,
        instance_id: None,
        agent_id: None,
        session_info: None,
        model: None,
        tokens: None,
        cwd: None,
        active_dispatch_id: None,
        thread_channel_id: None,
        turn_start_nonce: None,
        dispatched_origin: false,
    };
    let (tx, _) = begin_hook_session_pg(pool, params, Some(identity), None, None, None)
        .await
        .map_err(|error| format!("{error:?}"))?;
    Ok(tx)
}

pub async fn begin_selector_clear<'a>(
    pool: &'a PgPool,
    session_key: &str,
    close_row: bool,
) -> Result<(sqlx::Transaction<'a, sqlx::Postgres>, Option<SelectorClear>), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin session selector clear transaction: {error}"))?;
    let session_id =
        crate::db::dispatched_session_canonical_identity::resolve_session_id_for_mutation_pg(
            &mut tx,
            session_key,
        )
        .await
        .map_err(|error| format!("resolve session selector clear locator: {error:?}"))?;
    let cleared = match session_id {
        Some(session_id) => sqlx::query_as(
            "WITH prior AS MATERIALIZED (
                 SELECT provider, identity_kind, COALESCE(NULLIF(thread_channel_id,''),channel_id) AS channel,
                        discord_token_hash AS token, claude_session_id AS shared, raw_provider_session_id AS raw
                 FROM sessions WHERE id=$1
             )
             UPDATE sessions
             SET claude_session_id = NULL,
                 raw_provider_session_id = NULL,
                 claude_session_id_recorded_at = NULL,
                 raw_provider_transcript_len_watermark = 0,
                 raw_provider_transcript_watermark_session_id = NULL,
                 raw_provider_transcript_growth_proven = FALSE,
                 tokens = 0, status = CASE WHEN $3 THEN 'disconnected' ELSE status END,
                 active_dispatch_id = CASE WHEN $3 THEN NULL ELSE active_dispatch_id END
             FROM prior WHERE id = $1
               AND hosted_execution IS NULL
               AND COALESCE(channel_id, '') <> ALL($2::TEXT[])
               AND COALESCE(thread_channel_id, '') <> ALL($2::TEXT[]) RETURNING prior.*",
        )
        .bind(session_id)
        .bind(crate::config::session_hosts::configured_channel_ids())
        .bind(close_row)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| format!("clear postgres session selectors: {error}"))?,
        None => None,
    };
    Ok((tx, cleared))
}
