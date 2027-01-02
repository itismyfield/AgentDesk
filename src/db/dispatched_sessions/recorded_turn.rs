use sqlx::PgPool;

use crate::domain::provider::ProviderKind;

#[derive(sqlx::FromRow)]
pub struct BootTurn {
    id: i64,
    version: String,
    pub channel_id: String,
    pub hosted_execution: Option<serde_json::Value>,
}

impl BootTurn {
    pub async fn local_pg(
        pool: &PgPool,
        node: &str,
        provider: &ProviderKind,
        token_hash: &str,
    ) -> Result<Vec<Self>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, xmin::text AS version, channel_id, hosted_execution FROM sessions
              WHERE instance_id=$1 AND provider=$2 AND discord_token_hash=$3
                AND identity_kind='discord_channel' AND channel_id IS NOT NULL
                AND status IN ('turn_active','working') AND closed_at IS NULL
                AND active_dispatch_id IS NULL",
        )
        .bind(node)
        .bind(provider.as_str())
        .bind(token_hash)
        .fetch_all(pool)
        .await
    }

    pub async fn settle_pg(self, pool: &PgPool) -> Result<(), sqlx::Error> {
        let updated = sqlx::query(
            "UPDATE sessions SET
                status=CASE WHEN hosted_execution->>'state'='retired'
                            THEN session_idle_status(sessions, hosted_execution) ELSE 'idle' END,
                active_turn_nonce=CASE WHEN hosted_execution->>'state'='retired' THEN active_turn_nonce END
              WHERE id=$1 AND xmin::text=$2
                AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)",
        )
        .bind(self.id)
        .bind(self.version)
        .execute(pool)
        .await?;
        if updated.rows_affected() > 0
            && self
                .hosted_execution
                .as_ref()
                .and_then(|v| v["state"].as_str())
                != Some("retired")
        {
            tracing::info!(channel_id = %self.channel_id, reason = "boot_settled", "active_turn_nonce set to NULL");
        }
        Ok(())
    }
}

pub async fn announce_tool_pg(
    pool: &PgPool,
    (channel_id, turn_nonce): (&str, &str),
    turn_id: &str,
    (name, started_at): (Option<&str>, Option<String>),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT adk_notify_dashboard('turn', $1::text, NULL, 'updated', NULL,
                jsonb_build_object('agent_id', agent_id, 'channel_id', channel_id, 'running', TRUE,
                    'session_key', session_key, 'tool', jsonb_build_object('name', $4::text, 'started_at', $5::text)))
           FROM sessions
          WHERE channel_id=$2 AND active_turn_nonce=$3 AND agent_id IS NOT NULL",
    )
    .bind(turn_id)
    .bind(channel_id)
    .bind(turn_nonce)
    .bind(name)
    .bind(started_at)
    .execute(pool)
    .await
    .map(drop)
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
        local_node: Option<String>,
    ) -> Result<(), sqlx::Error> {
        let updated = sqlx::query(
            "UPDATE sessions s SET status=session_idle_status(s, hosted_execution),
                    active_turn_nonce=NULL, last_heartbeat=NOW(),
                    tokens=CASE WHEN $5::bigint IS NOT NULL AND hosted_execution->>'execution_nonce'=$4 THEN $5 ELSE tokens END,
                    tokens_updated_at=CASE WHEN $5::bigint IS NOT NULL AND hosted_execution->>'execution_nonce'=$4 THEN NOW() ELSE tokens_updated_at END
             WHERE provider IN ('antigravity','claude','codex') AND identity_kind='discord_channel'
               AND channel_id=$1 AND discord_token_hash=$2
               AND ((active_turn_nonce=$3 AND hosted_execution->>'execution_nonce'=$4)
                 OR (provider='antigravity' AND active_turn_nonce=$3 AND hosted_execution IS NULL AND $4 IS NOT NULL
                     AND instance_id=$6 AND closed_at IS NULL AND status IN ('turn_active','working')
                     AND active_dispatch_id IS NULL AND active_turn_delivery_outbox_id IS NULL
                     AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)
                     AND NOT EXISTS (SELECT 1 FROM sessions other WHERE other.id<>s.id
                       AND other.provider=s.provider AND other.identity_kind=s.identity_kind
                       AND other.channel_id=s.channel_id))
                 OR (active_turn_nonce IS NULL AND (hosted_execution IS NULL
                     OR hosted_execution->>'state'='retired'
                     OR hosted_execution->>'execution_nonce'=$4)))",
        )
        .bind(self.channel_id)
        .bind(self.discord_token_hash)
        .bind(self.turn_nonce)
        .bind(execution)
        .bind(tokens)
        .bind(local_node)
        .execute(pool)
        .await?;
        if updated.rows_affected() > 0 {
            tracing::info!(channel_id = %self.channel_id, reason = "recorded_turn_settled", "active_turn_nonce set to NULL");
        }
        if updated.rows_affected() == 0
            && sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE provider='antigravity'
               AND identity_kind='discord_channel' AND channel_id=$1 AND discord_token_hash=$2
               AND active_turn_nonce=$3 AND hosted_execution IS NULL)",
            )
            .bind(self.channel_id)
            .bind(self.discord_token_hash)
            .bind(self.turn_nonce)
            .fetch_one(pool)
            .await?
        {
            return Err(sqlx::Error::RowNotFound);
        }
        Ok(())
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
