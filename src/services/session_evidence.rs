//! Session binding selection from one stored snapshot and live provider defaults.

use crate::db::session_evidence::{SessionEvidence, load_session_evidence_rows_pg};
use sqlx::PgPool;
use std::collections::BTreeMap;

pub async fn load_session_evidence_pg(
    pool: &PgPool,
    identifier: &str,
) -> Result<Vec<SessionEvidence>, sqlx::Error> {
    let rows = load_session_evidence_rows_pg(pool, identifier).await?;
    let mut targets = BTreeMap::new();
    let mut matched_rows: BTreeMap<String, Vec<(bool, SessionEvidence)>> = BTreeMap::new();
    for row in rows {
        let (agent_id, bindings) = row.decode_binding()?;
        let channel_id = if agent_id == identifier {
            bindings.primary_channel()
        } else {
            Some(identifier.to_string())
        };
        let provider = channel_id
            .as_ref()
            .and_then(|channel| bindings.provider_for_channel(|bound| bound == channel))
            .map(|provider| provider.as_str().to_string());
        let matched = row.matches_session(&channel_id, &provider)?;
        let target = targets
            .entry(agent_id.clone())
            .or_insert((channel_id, provider));
        if matched {
            matched_rows.entry(agent_id.clone()).or_default().push((
                row.decode_is_terminal()?,
                SessionEvidence {
                    agent_id,
                    channel_id: target.0.clone(),
                    provider: target.1.clone(),
                    session_key: row.decode_session_key()?,
                    raw_provider_session_id: row.decode_raw_provider_session_id()?,
                },
            ));
        }
    }
    let mut evidence = Vec::new();
    for (agent_id, (channel_id, provider)) in targets {
        match matched_rows.remove(&agent_id) {
            // #8519: an ended legacy key beside a live one is history, not an overlap.
            // Live rows win; an agent with only ended rows keeps its newest (ordered by s.id).
            Some(rows) if rows.iter().any(|(ended, _)| !ended) => evidence.extend(
                rows.into_iter()
                    .filter(|(ended, _)| !ended)
                    .map(|(_, row)| row),
            ),
            Some(mut rows) => evidence.extend(rows.pop().map(|(_, row)| row)),
            None => evidence.push(SessionEvidence {
                agent_id,
                channel_id,
                provider,
                session_key: None,
                raw_provider_session_id: None,
            }),
        }
    }
    Ok(evidence)
}
