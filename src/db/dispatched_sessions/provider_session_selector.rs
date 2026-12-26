use sqlx::PgPool;
use sqlx::postgres::PgQueryResult;
use sqlx::types::Json;

use super::hosted_execution::record::HostedExecution;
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

fn exclusive_provider_session(provider: Option<&ProviderKind>) -> bool {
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
               AND claude_session_id IS NOT DISTINCT FROM $6 AND raw_provider_session_id IS NOT DISTINCT FROM $7",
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
               AND raw_provider_session_id IS NOT DISTINCT FROM $10",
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

impl HostedExecution {
    pub async fn claim_turn_pg(
        &self,
        pool: &PgPool,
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
        .bind(Json(self))
        .bind(turn_nonce)
        .fetch_one(pool)
        .await
    }

    pub async fn discard_selector_pg(
        &self,
        pool: &PgPool,
        selector: &str,
        turn_nonce: &str,
    ) -> Result<bool, sqlx::Error> {
        let owner = &self.owner;
        sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=NULL
               WHERE provider='antigravity' AND identity_kind='discord_channel'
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
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
    }

    pub async fn bind_selector_pg(
        &self,
        pool: &PgPool,
        selector: &str,
        previous: Option<&str>,
        turn_nonce: &str,
    ) -> Result<bool, sqlx::Error> {
        let owner = &self.owner;
        sqlx::query(
            "UPDATE sessions SET raw_provider_session_id=$1, status='turn_active',
                    active_turn_nonce=$7, last_heartbeat=NOW()
               WHERE provider='antigravity' AND identity_kind='discord_channel'
                 AND discord_token_hash=$2 AND channel_id=$3 AND instance_id=$4
                 AND hosted_execution=$5 AND (raw_provider_session_id IS NOT DISTINCT FROM $6 OR raw_provider_session_id=$1)
                 AND (active_turn_nonce IS NULL OR active_turn_nonce=$7 OR status IN ('idle','disconnected'))",
        )
        .bind(selector)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(&owner.owner_node)
        .bind(Json(self))
        .bind(previous)
        .bind(turn_nonce)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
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
               WHERE provider='antigravity' AND identity_kind='discord_channel'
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
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
    }
}

pub struct RecordedTurn<'a> {
    pub channel_id: &'a str,
    pub discord_token_hash: &'a str,
    pub turn_nonce: &'a str,
}

impl RecordedTurn<'_> {
    pub async fn settle_pg(
        &self,
        pool: &PgPool,
        execution: Option<String>,
        tokens: Option<i64>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE sessions SET status='idle', active_turn_nonce=NULL, last_heartbeat=NOW(),
                    tokens=CASE WHEN $5::bigint IS NOT NULL AND hosted_execution->>'execution_nonce'=$4 THEN $5 ELSE tokens END,
                    tokens_updated_at=CASE WHEN $5::bigint IS NOT NULL AND hosted_execution->>'execution_nonce'=$4 THEN NOW() ELSE tokens_updated_at END
             WHERE provider IN ('antigravity','claude','codex') AND identity_kind='discord_channel'
               AND channel_id=$1 AND discord_token_hash=$2
               AND ((active_turn_nonce=$3 AND hosted_execution->>'execution_nonce'=$4)
                 OR (active_turn_nonce IS NULL AND (hosted_execution IS NULL
                     OR hosted_execution->>'state'='retired'
                     OR hosted_execution->>'execution_nonce'=$4)))",
        )
        .bind(self.channel_id)
        .bind(self.discord_token_hash)
        .bind(self.turn_nonce)
        .bind(execution)
        .bind(tokens)
        .execute(pool)
        .await
        .map(drop)
    }

    pub async fn disconnect_retired_pg(
        &self,
        pool: &PgPool,
        (session_id, hosted): (i64, serde_json::Value),
        (provider, node): (&ProviderKind, &str),
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE sessions s SET active_turn_nonce=NULL, status='disconnected'
              WHERE id=$1 AND hosted_execution=$2 AND active_turn_nonce=$3
                AND provider=$4 AND identity_kind='discord_channel' AND channel_id=$5
                AND discord_token_hash=$6 AND (instance_id IS NULL OR instance_id=$7)
                AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)
                AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id<>s.id
                  AND other.provider=s.provider AND other.identity_kind=s.identity_kind
                  AND other.channel_id=s.channel_id)",
        )
        .bind(session_id)
        .bind(hosted)
        .bind(self.turn_nonce)
        .bind(provider.as_str())
        .bind(self.channel_id)
        .bind(self.discord_token_hash)
        .bind(node)
        .execute(pool)
        .await
        .map(drop)
    }
}
