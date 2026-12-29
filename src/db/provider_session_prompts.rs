use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, types::Json};

#[derive(Clone, FromRow)]
pub struct SessionPrompt {
    pub provider: String,
    pub channel_id: String,
    pub provider_session_id: String,
    pub source_turn_id: String,
    pub started_at: DateTime<Utc>,
    pub system_prompt: String,
    pub anchor_count: i64,
    pub anchors: Option<Json<serde_json::Value>>,
}

pub async fn fetch(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    session: &str,
) -> Result<Option<SessionPrompt>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM provider_session_system_prompts WHERE provider=$1 AND channel_id=$2 AND provider_session_id=$3")
        .bind(provider).bind(channel).bind(session).fetch_optional(pool).await
}

pub async fn fetch_latest_session_id(
    pool: &PgPool,
    provider: &str,
    channel: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT provider_session_id FROM provider_session_system_prompts WHERE provider=$1 AND channel_id=$2 ORDER BY started_at DESC, provider_session_id DESC LIMIT 1")
        .bind(provider).bind(channel).fetch_optional(pool).await
}

#[derive(FromRow)]
pub struct DiscordGuideSource {
    #[sqlx(flatten)]
    pub prompt: SessionPrompt,
    pub launch_base: Option<String>,
    pub launch_runtime: Option<String>,
}

pub async fn fetch_discord_guide(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    session: &str,
) -> Result<Option<DiscordGuideSource>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.*, b.content_sha256 AS launch_base, r.content_sha256 AS launch_runtime
         FROM provider_session_system_prompts p
         LEFT JOIN prompt_manifests m ON m.turn_id=p.source_turn_id AND m.channel_id=p.channel_id
         LEFT JOIN prompt_manifest_layers b ON b.manifest_id=m.id AND b.layer_name='base_discord' AND b.enabled
         LEFT JOIN prompt_manifest_layers r ON r.manifest_id=m.id AND r.layer_name='agentdesk_runtime_guide' AND r.enabled
         WHERE p.provider=$1 AND p.channel_id=$2 AND p.provider_session_id=$3",
    )
    .bind(provider)
    .bind(channel)
    .bind(session)
    .fetch_optional(pool)
    .await
}

pub async fn replace_discord_guide(
    pool: &PgPool,
    row: &SessionPrompt,
    updated: &str,
    deadline: DateTime<Utc>,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE provider_session_system_prompts SET system_prompt=$4
        WHERE ctid=(SELECT ctid FROM provider_session_system_prompts
        WHERE provider=$1 AND channel_id=$2 AND provider_session_id=$3 AND system_prompt=$5
        FOR UPDATE SKIP LOCKED)",
    )
    .bind(&row.provider)
    .bind(&row.channel_id)
    .bind(&row.provider_session_id)
    .bind(updated)
    .bind(&row.system_prompt)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 || Utc::now() >= deadline {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn fetch_latest(
    pool: &PgPool,
    provider: &str,
    channel: &str,
) -> Result<Option<SessionPrompt>, sqlx::Error> {
    sqlx::query_as("SELECT * FROM provider_session_system_prompts WHERE provider=$1 AND channel_id=$2 ORDER BY started_at DESC, provider_session_id DESC LIMIT 1")
        .bind(provider).bind(channel).fetch_optional(pool).await
}

pub async fn save(pool: &PgPool, prompt: &SessionPrompt) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "session-prompt:{}:{}",
            prompt.provider, prompt.channel_id
        ))
        .execute(&mut *tx)
        .await?;
    let inserted = sqlx::query("INSERT INTO provider_session_system_prompts (provider,channel_id,provider_session_id,source_turn_id,started_at,system_prompt,anchor_count,anchors) VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING")
        .bind(&prompt.provider).bind(&prompt.channel_id).bind(&prompt.provider_session_id)
        .bind(&prompt.source_turn_id).bind(prompt.started_at).bind(&prompt.system_prompt)
        .bind(prompt.anchor_count).bind(&prompt.anchors).execute(&mut *tx).await?.rows_affected();
    if inserted > 0 {
        sqlx::query("DELETE FROM provider_session_system_prompts WHERE provider=$1 AND channel_id=$2 AND provider_session_id NOT IN (SELECT provider_session_id FROM provider_session_system_prompts WHERE provider=$1 AND channel_id=$2 ORDER BY (provider_session_id=$3) DESC, started_at DESC, provider_session_id DESC LIMIT 5)")
            .bind(&prompt.provider).bind(&prompt.channel_id).bind(&prompt.provider_session_id)
            .execute(&mut *tx).await?;
    }
    tx.commit().await
}

#[cfg(test)]
#[path = "provider_session_prompts/store_pg_fixture_test_support.rs"]
mod store_pg_fixture;
#[cfg(test)]
mod tests;
