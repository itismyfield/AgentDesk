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
               SELECT st.id, st.turn_id, d.kanban_card_id, d.title AS dispatch_title
                 FROM session_transcripts st
                 LEFT JOIN sessions s ON s.session_key = st.session_key
                 LEFT JOIN task_dispatches d ON d.id = st.dispatch_id
                WHERE COALESCE(NULLIF(BTRIM(st.agent_id), ''), NULLIF(BTRIM(s.agent_id), ''),
                               d.to_agent_id) = $1
                ORDER BY st.created_at DESC, st.id DESC LIMIT $2
           ), targets AS NOT MATERIALIZED (
               SELECT entity_id, action, NULLIF(BTRIM(detail->>'parent_turn_id'), '') AS parent_id
                 FROM audit_logs
                WHERE entity_type = 'delegation_target' AND actor = 'agent-handoff'
                  AND jsonb_typeof(detail->'parent_turn_id') = 'string'
           ), parents AS (
               SELECT p.id, MIN(a.parent_id) AS parent_turn_id
                 FROM page p
                 JOIN turns t ON t.turn_id = p.turn_id AND (t.agent_id IS NULL OR t.agent_id = $1)
                 CROSS JOIN LATERAL unnest(t.consumed_origin_ids) AS o(origin)
                 JOIN targets a ON a.entity_id = o.origin AND a.action = 'channel=' || t.channel_id
                WHERE a.parent_id <> p.turn_id
                GROUP BY p.id HAVING COUNT(DISTINCT a.parent_id) = 1
           ), children AS (
               SELECT p.id, ARRAY_AGG(DISTINCT ct.turn_id ORDER BY ct.turn_id) AS child_turn_ids
                 FROM page p
                 JOIN targets a ON a.parent_id = p.turn_id
                 JOIN turns ct ON ct.consumed_origin_ids @> ARRAY[a.entity_id]::TEXT[]
                              AND a.action = 'channel=' || ct.channel_id
                WHERE ct.turn_id <> p.turn_id
                GROUP BY p.id
           )
           SELECT st.id, st.turn_id, st.session_key, st.channel_id, st.agent_id, st.provider,
                  st.dispatch_id, p.kanban_card_id, p.dispatch_title, c.title AS card_title,
                  c.github_issue_number, st.user_message, st.assistant_message,
                  CASE WHEN t.input_tokens > 0 THEN t.input_tokens END AS input_tokens,
                  CASE WHEN t.output_tokens > 0 THEN t.output_tokens END AS output_tokens,
                  CASE WHEN t.cache_create_tokens > 0 THEN t.cache_create_tokens END AS cache_create_tokens,
                  CASE WHEN t.cache_read_tokens > 0 THEN t.cache_read_tokens END AS cache_read_tokens,
                  parents.parent_turn_id, children.child_turn_ids, st.events_json AS events,
                  st.duration_ms::BIGINT AS duration_ms,
                  COALESCE(to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS'), '') AS created_at
             FROM page p JOIN session_transcripts st ON st.id = p.id
             LEFT JOIN parents ON parents.id = p.id
             LEFT JOIN children ON children.id = p.id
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
