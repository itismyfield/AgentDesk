use sqlx::PgPool;
use sqlx::postgres::PgQueryResult;
use sqlx::types::Json;

use super::hosted_execution::record::HostedExecution;
use crate::db::postgres::shared_config::Setting;
use crate::domain::provider::ProviderKind;

#[derive(sqlx::FromRow)]
pub struct ProviderSessionIds {
    pub channel_id: Option<String>,
    pub discord_token_hash: Option<String>,
    pub instance_id: Option<String>,
    pub resolved_session_key: String,
    pub claude_session_id: Option<String>,
    pub raw_provider_session_id: Option<String>,
    pub id: i64,
    pub provider_resume_fence: Option<serde_json::Value>,
    pub codex_recorded_at: Option<chrono::DateTime<chrono::Utc>>,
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
                    raw_provider_session_id, cwd, id, provider_resume_fence,
                    CASE WHEN provider = 'codex' AND NOT EXISTS (
                        SELECT 1 FROM channel_session_clear_boundaries b WHERE b.channel_id = sessions.channel_id
                          AND b.recent_context #>> '{previous_session,session_id}' IN (claude_session_id, raw_provider_session_id))
                         THEN claude_session_id_recorded_at END AS codex_recorded_at,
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
    pub cleared_id: i64,
    pub identity_kind: Option<String>,
    pub provider: String,
    pub channel: Option<String>,
    pub token: Option<String>,
    pub shared: Option<String>,
    pub raw: Option<String>,
}

impl ProviderSessionIds {
    pub async fn save_channel_cwd_pg(
        &self,
        pool: &PgPool,
        provider: &ProviderKind,
        channel_id: &str,
        cwd: &str,
    ) -> Result<PgQueryResult, sqlx::Error> {
        sqlx::query(
            "UPDATE sessions SET cwd = $1, channel_id = $2
             WHERE session_key = $3 AND (channel_id = $2 OR channel_id IS NULL) AND provider = $4
               AND cwd IS NOT DISTINCT FROM $5
               AND claude_session_id IS NOT DISTINCT FROM $6 AND raw_provider_session_id IS NOT DISTINCT FROM $7
               AND NOT EXISTS (SELECT 1 FROM external_threads WHERE thread_id = $2)",
        )
        .bind(cwd)
        .bind(channel_id)
        .bind(&self.resolved_session_key)
        .bind(provider.as_str())
        .bind(&self.cwd)
        .bind(&self.claude_session_id)
        .bind(&self.raw_provider_session_id)
        .execute(pool)
        .await
    }

    pub async fn save_hosted_cwd_pg(
        &self,
        pool: &PgPool,
        (session_id, session_key): (i64, &str),
        (provider, channel_id, token_hash): (&ProviderKind, &str, &str),
        hosted: &serde_json::Value,
        cwd: &str,
    ) -> Result<PgQueryResult, sqlx::Error> {
        sqlx::query(
            "UPDATE sessions SET cwd = $1
             WHERE id = $2 AND session_key = $3 AND channel_id = $4
               AND provider = $5 AND discord_token_hash = $6
               AND hosted_execution = $7 AND cwd IS NOT DISTINCT FROM $8
               AND claude_session_id IS NOT DISTINCT FROM $9
               AND raw_provider_session_id IS NOT DISTINCT FROM $10
               AND NOT EXISTS (SELECT 1 FROM external_threads
                               WHERE thread_id = $4 AND bind_state IN ('registered', 'managed'))",
        )
        .bind(cwd)
        .bind(session_id)
        .bind(session_key)
        .bind(channel_id)
        .bind(provider.as_str())
        .bind(token_hash)
        .bind(hosted)
        .bind(&self.cwd)
        .bind(&self.claude_session_id)
        .bind(&self.raw_provider_session_id)
        .execute(pool)
        .await
    }
}

fn conversation_folder(conversation: &str) -> Setting<'_> {
    Setting("agy_conversation", conversation)
}

pub async fn conversation_folder_pg(
    pool: &PgPool,
    conversation: &str,
) -> sqlx::Result<Option<String>> {
    Ok(conversation_folder(conversation)
        .read(pool)
        .await?
        .map(|place| place.split(':').next().unwrap_or_default().to_owned()))
}

pub async fn session_moved_pg(
    pool: &PgPool,
    channel: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE sessions SET last_progress_at = LEAST($2, NOW())
         WHERE COALESCE(NULLIF(thread_channel_id, ''), channel_id) = $1 AND status = 'turn_active'
           AND (last_progress_at IS NULL OR last_progress_at < $2)",
    )
    .bind(channel)
    .bind(at)
    .execute(pool)
    .await?;
    Ok(())
}

impl HostedExecution {
    pub async fn claim_turn_pg(
        &self,
        pool: &PgPool,
        raw: &serde_json::Value,
        turn_nonce: Option<String>,
    ) -> Result<bool, sqlx::Error> {
        let owner = &self.owner;
        sqlx::query_scalar(
            "WITH owned AS (SELECT id FROM sessions WHERE provider=$1 AND identity_kind='discord_channel' AND channel_id=$2
                AND discord_token_hash=$3 AND instance_id=$4 AND hosted_execution=$5 FOR UPDATE),
             claimed AS (UPDATE sessions s SET status='turn_active',active_turn_nonce=$6,last_heartbeat=NOW()
                WHERE id=(SELECT id FROM owned) AND $6::text IS NOT NULL
                  AND (active_turn_nonce IS NULL OR active_turn_nonce=$6) AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)
                RETURNING id)
             SELECT EXISTS(SELECT id FROM claimed UNION ALL SELECT id FROM owned WHERE $6::text IS NULL)",
        )
        .bind(&owner.provider)
        .bind(&owner.channel_id)
        .bind(&owner.discord_token_hash)
        .bind(&owner.owner_node)
        .bind(raw)
        .bind(turn_nonce)
        .fetch_one(pool)
        .await
    }

    pub async fn discard_selector_pg(
        &self,
        pool: &PgPool,
        selector: &str,
        turn_nonce: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let owner = &self.owner;
        sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=NULL,
                    claude_session_id=CASE WHEN provider='antigravity' THEN claude_session_id END
               WHERE provider=$7 AND identity_kind='discord_channel'
                 AND discord_token_hash=$1 AND channel_id=$2 AND instance_id=$3
                 AND hosted_execution=$4 AND raw_provider_session_id=$5
                 AND (active_turn_nonce IS NULL OR active_turn_nonce=$6 OR status IN ('idle','disconnected'))",
        )
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .bind(Json(self))
        .bind(selector)
        .bind(turn_nonce)
        .bind(&owner.provider)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
    }

    pub async fn bind_selector_pg(
        &self,
        pool: &PgPool,
        selector: &str,
        previous: Option<&str>,
        turn_nonce: Option<&str>,
        folder: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let owner = &self.owner;
        let mut tx = pool.begin().await?;
        let bound = sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=$1,
                    status=CASE WHEN $7::text IS NULL THEN 'idle' ELSE 'turn_active' END,
                    active_turn_nonce=$7, last_heartbeat=NOW(), provider_resume_fence=NULL,
                    claude_session_id=CASE WHEN provider='antigravity' THEN claude_session_id ELSE $1 END,
                    claude_session_id_recorded_at=CASE WHEN provider='antigravity' OR claude_session_id=$1
                        THEN claude_session_id_recorded_at ELSE NOW() END
               WHERE provider=$8 AND identity_kind='discord_channel'
                 AND discord_token_hash=$2 AND channel_id=$3 AND instance_id=$4
                 AND hosted_execution=$5 AND (raw_provider_session_id IS NOT DISTINCT FROM $6 OR raw_provider_session_id=$1)
                 AND (active_turn_nonce IS NULL OR active_turn_nonce=$7 OR status IN ('idle','disconnected'))
                 AND ($9::text IS NULL OR raw_provider_session_id=$1 OR NOT EXISTS (
                      SELECT 1 FROM sessions other WHERE other.id <> sessions.id AND other.provider=$8
                        AND $1 IN (other.claude_session_id, other.raw_provider_session_id)))",
        )
        .bind(selector)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .bind(Json(self))
        .bind(previous)
        .bind(turn_nonce)
        .bind(&owner.provider)
        .bind(folder)
        .execute(&mut *tx)
        .await?;
        if bound.rows_affected() != 1 {
            return Ok(false);
        }
        if let Some(folder) = folder {
            let place = format!("{folder}:{}", owner.channel_id);
            conversation_folder(selector)
                .put(&mut *tx, &place, true)
                .await?;
        }
        tx.commit().await?;
        if turn_nonce.is_none() {
            tracing::info!(channel_id = %owner.channel_id, reason = "selector_bound_without_turn", "active_turn_nonce set to NULL");
        }
        Ok(true)
    }

    pub async fn heartbeat_turn_pg(
        &self,
        pool: &PgPool,
        selector: Option<&str>,
        turn_nonce: &str,
    ) -> Result<bool, sqlx::Error> {
        let owner = &self.owner;
        sqlx::query(
            "UPDATE sessions SET last_heartbeat=NOW()
               WHERE provider=$7 AND identity_kind='discord_channel'
                 AND discord_token_hash=$1 AND channel_id=$2 AND instance_id=$3
                 AND hosted_execution=$4 AND raw_provider_session_id=$5
                 AND active_turn_nonce=$6 AND status='turn_active'",
        )
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .bind(Json(self))
        .bind(selector)
        .bind(turn_nonce)
        .bind(&owner.provider)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
    }
}
