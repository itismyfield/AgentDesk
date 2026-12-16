use super::TranscriptView;
use crate::utils::api::clamp_api_limit;
use serde_json::{Value, json};

pub async fn list_transcripts_pg(
    pool: &sqlx::PgPool,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query_as::<_, TranscriptView>(
        r#"WITH page AS MATERIALIZED (
               SELECT st.id, st.turn_id, st.dispatch_id, st.agent_id,
                      d.kanban_card_id, d.parent_dispatch_id, d.title AS dispatch_title
                 FROM session_transcripts st
                 LEFT JOIN sessions s ON s.session_key = st.session_key
                 LEFT JOIN task_dispatches d ON d.id = st.dispatch_id
                WHERE COALESCE(NULLIF(BTRIM(st.agent_id), ''), NULLIF(BTRIM(s.agent_id), ''),
                               d.to_agent_id) = $1
                ORDER BY st.created_at DESC, st.id DESC LIMIT $2
           ), edges AS (
               SELECT dispatch_id, parent_dispatch_id AS peer, true AS is_parent
                 FROM page WHERE parent_dispatch_id IS NOT NULL
               UNION
               SELECT p.dispatch_id, d.id, false
                 FROM page p JOIN task_dispatches d ON d.parent_dispatch_id = p.dispatch_id
           ), ids AS (
               SELECT dispatch_id FROM edges UNION SELECT peer FROM edges
           ), evidence AS (
               SELECT dispatch_id, turn_id FROM ids JOIN session_transcripts USING (dispatch_id)
               UNION
               SELECT dispatch_id, turn_id FROM ids JOIN session_transcripts_archive USING (dispatch_id)
           ), unambiguous AS (
               SELECT dispatch_id, MIN(turn_id) AS turn_id FROM evidence
                GROUP BY dispatch_id HAVING COUNT(*) = 1
           ), links AS (
               SELECT p.id,
                      MAX(peer.turn_id) FILTER (WHERE e.is_parent) AS parent_turn_id,
                      ARRAY_AGG(peer.turn_id ORDER BY peer.turn_id)
                          FILTER (WHERE NOT e.is_parent) AS child_turn_ids
                 FROM page p
                 JOIN unambiguous own ON own.dispatch_id = p.dispatch_id AND own.turn_id = p.turn_id
                 JOIN edges e ON e.dispatch_id = p.dispatch_id AND e.peer <> p.dispatch_id
                 JOIN unambiguous peer ON peer.dispatch_id = e.peer
                 JOIN session_transcripts live ON live.turn_id = peer.turn_id AND live.dispatch_id = e.peer
                 JOIN task_dispatches d ON d.id = e.peer
                WHERE BTRIM(p.agent_id) = $1 AND BTRIM(live.agent_id) = $1
                  AND d.kanban_card_id IS NOT DISTINCT FROM p.kanban_card_id
                GROUP BY p.id
           )
           SELECT st.id, st.turn_id, st.session_key, st.channel_id, st.agent_id, st.provider,
                  st.dispatch_id, p.kanban_card_id, p.dispatch_title, c.title AS card_title,
                  c.github_issue_number, st.user_message, st.assistant_message,
                  CASE WHEN t.input_tokens > 0 THEN t.input_tokens END AS input_tokens,
                  CASE WHEN t.output_tokens > 0 THEN t.output_tokens END AS output_tokens,
                  CASE WHEN t.cache_create_tokens > 0 THEN t.cache_create_tokens END AS cache_create_tokens,
                  CASE WHEN t.cache_read_tokens > 0 THEN t.cache_read_tokens END AS cache_read_tokens,
                  links.parent_turn_id, links.child_turn_ids, st.events_json AS events,
                  st.duration_ms::BIGINT AS duration_ms,
                  COALESCE(to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS'), '') AS created_at
             FROM page p JOIN session_transcripts st ON st.id = p.id
             LEFT JOIN links ON links.id = p.id
             LEFT JOIN kanban_cards c ON c.id = p.kanban_card_id
             LEFT JOIN turns t ON t.turn_id = st.turn_id AND (t.agent_id IS NULL OR t.agent_id = $1)
            ORDER BY st.created_at DESC, st.id DESC"#,
    )
    .bind(agent_id)
    .bind(clamp_api_limit(Some(limit)) as i64)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|mut row| {
            row.project_events();
            json!(row)
        })
        .collect())
}
