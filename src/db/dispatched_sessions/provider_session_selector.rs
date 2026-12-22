use sqlx::PgPool;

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

pub async fn claude_resume_bound_elsewhere_pg<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    session_id: i64,
    target: uuid::Uuid,
) -> Result<bool, String> {
    let owners = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT provider, session_key FROM sessions
         WHERE id <> $1 AND (LOWER(BTRIM(claude_session_id)) = ANY($2)
                          OR LOWER(BTRIM(raw_provider_session_id)) = ANY($2))",
    )
    .bind(session_id)
    .bind(vec![
        target.to_string(),
        target.simple().to_string(),
        target.braced().to_string(),
        target.urn().to_string(),
    ])
    .fetch_all(executor)
    .await
    .map_err(|error| format!("load Claude resume owner: {error}"))?;
    Ok(owners.into_iter().any(|(provider, key)| {
        crate::domain::session_identity::naming::recorded_provider(
            provider.as_deref(),
            key.as_deref(),
        )
        .is_none_or(|provider| provider == crate::domain::provider::ProviderKind::Claude)
    }))
}

pub async fn rebind_session_provider_by_id_pg(
    pool: &PgPool,
    session_id: i64,
    target_cwd: &str,
    target_session_id: &str,
    claude: bool,
) -> Result<Option<u64>, String> {
    let mut tx = if claude {
        let target = uuid::Uuid::parse_str(target_session_id)
            .map_err(|error| format!("parse Claude resume target: {error}"))?;
        let mut tx = pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(|error| format!("begin Claude resume: {error}"))?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1::uuid::text, 9054))")
            .bind(target)
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("lock Claude resume target: {error}"))?;
        if claude_resume_bound_elsewhere_pg(&mut *tx, session_id, target).await? {
            return Ok(None);
        }
        Some(tx)
    } else {
        None
    };
    let query = sqlx::query(
        "UPDATE sessions
         SET cwd = $2,
             claude_session_id = $3,
             raw_provider_session_id = $3,
             claude_session_id_recorded_at = CASE
               WHEN claude_session_id IS DISTINCT FROM $3 THEN NOW()
               ELSE COALESCE(claude_session_id_recorded_at, NOW())
             END
         WHERE id = $1",
    )
    .bind(session_id)
    .bind(target_cwd)
    .bind(target_session_id);
    let result = match &mut tx {
        Some(tx) => query.execute(&mut **tx).await,
        None => query.execute(pool).await,
    }
    .map_err(|error| format!("rebind session #{session_id} provider binding: {error}"))?;
    if let Some(tx) = tx {
        tx.commit()
            .await
            .map_err(|error| format!("commit Claude resume: {error}"))?;
    }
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
