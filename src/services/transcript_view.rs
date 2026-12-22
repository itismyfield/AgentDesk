use serde::Serialize;
use serde_json::Value;

use crate::utils::api::clamp_api_limit;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TranscriptView {
    pub id: i64,
    pub turn_id: String,
    pub session_key: Option<String>,
    pub channel_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub dispatch_id: Option<String>,
    pub kanban_card_id: Option<String>,
    pub dispatch_title: Option<String>,
    pub card_title: Option<String>,
    pub github_issue_number: Option<i64>,
    pub user_message: String,
    pub assistant_message: String,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<i64>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<i64>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_create_tokens: Option<i64>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<i64>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[sqlx(skip)]
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<serde_json::Number>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_turn_ids: Option<Vec<String>>,
    #[cfg_attr(
        feature = "dashboard-ts",
        ts(as = "Vec<crate::db::session_transcripts::SessionTranscriptEvent>")
    )]
    pub events: Value,
    pub duration_ms: Option<i64>,
    pub created_at: String,
}

fn agreed<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

impl TranscriptView {
    fn project_events(&mut self) {
        let Some(events) = self.events.as_array_mut() else {
            self.events = Value::Array(Vec::new());
            return;
        };
        events.retain(Value::is_object);
        let roots = events.iter().filter(|e| e["parent_span_id"].is_null());
        self.model = agreed(
            roots
                .clone()
                .filter(|e| {
                    matches!(
                        e["kind"].as_str(),
                        Some("assistant" | "tool_use" | "result" | "error")
                    )
                })
                .filter_map(|e| e["model"].as_str())
                .filter(|id| {
                    !id.is_empty()
                        && id.len() <= 128
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_./:[]".contains(&b))
                }),
        )
        .map(str::to_owned);
        self.cost_usd = agreed(
            roots
                .filter(|e| matches!(e["kind"].as_str(), Some("result" | "error")))
                .filter_map(|e| e["cost_usd"].as_number())
                .filter(|n| n.as_f64().is_some_and(|value| value >= 0.0)),
        )
        .cloned();
        for fields in events.iter_mut().filter_map(Value::as_object_mut) {
            fields.remove("model");
            fields.remove("cost_usd");
            for key in ["exec_ms", "tokens", "queued_ms", "waiting_ms"] {
                if fields.get(key).is_some_and(|v| !v.is_u64()) {
                    fields.remove(key);
                }
            }
        }
    }
}

pub async fn list_transcripts_pg(
    pool: &sqlx::PgPool,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<TranscriptView>, sqlx::Error> {
    let mut rows = sqlx::query_as::<_, TranscriptView>(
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
    rows.iter_mut().for_each(TranscriptView::project_events);
    Ok(rows)
}
