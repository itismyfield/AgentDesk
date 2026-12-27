use crate::db::agents::load_all_agent_channel_bindings_pg;
use crate::db::session_evidence::{SessionEvidence, load_session_evidence_rows_pg};
use sqlx::PgPool;

pub async fn load_session_evidence_pg(
    pool: &PgPool,
    identifier: &str,
) -> Result<Vec<SessionEvidence>, sqlx::Error> {
    let mut targets = Vec::new();
    for (agent_id, bindings) in load_all_agent_channel_bindings_pg(pool).await? {
        let channel_id = if agent_id == identifier {
            bindings.primary_channel()
        } else if bindings.binds_channel(identifier) {
            Some(identifier.to_string())
        } else {
            continue;
        };
        let provider = channel_id
            .as_ref()
            .and_then(|channel| bindings.provider_for_channel(|bound| bound == channel))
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
