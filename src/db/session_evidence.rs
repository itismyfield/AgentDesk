use serde::Serialize;
use sqlx::PgPool;

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct SessionEvidence {
    pub agent_id: String,
    pub channel_id: Option<String>,
    pub provider: Option<String>,
    pub session_key: Option<String>,
    pub raw_provider_session_id: Option<String>,
}

pub async fn load_session_evidence_rows_pg(
    pool: &PgPool,
    target: &SessionEvidence,
) -> Result<Vec<SessionEvidence>, sqlx::Error> {
    sqlx::query_as(
        "SELECT $1::text AS agent_id, channel_id, provider, session_key, raw_provider_session_id
         FROM sessions
         WHERE (agent_id = $1 OR agent_id IS NULL)
           AND channel_id = $2 AND provider = $3
           AND thread_channel_id IS NULL
           AND identity_kind IS DISTINCT FROM 'scheduled_snapshot'
           AND session_key NOT LIKE '%:AgentDesk-' || provider || '-scheduled-%'
           AND LOWER(BTRIM(COALESCE(status, ''))) NOT IN ('disconnected', 'aborted')
         ORDER BY id",
    )
    .bind(&target.agent_id)
    .bind(&target.channel_id)
    .bind(&target.provider)
    .fetch_all(pool)
    .await
}
