use sqlx::PgPool;

use crate::domain::provider::ProviderKind;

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
            "UPDATE sessions SET status=session_idle_status(sessions, hosted_execution, $3),
                    active_turn_nonce=NULL, last_heartbeat=NOW(),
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
