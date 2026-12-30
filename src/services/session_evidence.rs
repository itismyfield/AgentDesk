use crate::db::agents::load_all_agent_channel_bindings_pg;
use crate::db::session_evidence::{SessionEvidence, load_session_evidence_rows_pg};
use sqlx::PgPool;

pub async fn load_session_evidence_pg(
    pool: &PgPool,
    identifier: &str,
) -> Result<Vec<SessionEvidence>, sqlx::Error> {
    let mut targets = Vec::new();
    for (agent_id, bindings) in load_all_agent_channel_bindings_pg(pool).await? {
        if agent_id != identifier && !bindings.binds_channel(identifier) {
            continue;
        }
        let channel_id = bindings.primary_channel();
        let provider = bindings
            .resolved_primary_provider_kind()
            .map(|provider| provider.as_str().to_string());
        targets.push(SessionEvidence {
            agent_id,
            channel_id,
            provider,
            session_key: None,
            raw_provider_session_id: None,
        });
    }
    if let [target] = targets.as_slice()
        && target.provider.is_some()
    {
        let sessions = load_session_evidence_rows_pg(pool, target).await?;
        if !sessions.is_empty() {
            return Ok(sessions);
        }
    }
    Ok(targets)
}
