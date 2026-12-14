use serde_json::{Number, Value};
use sqlx::PgPool;

use super::TranscriptView;
use crate::utils::api::clamp_api_limit;

#[derive(Clone, Copy)]
pub enum TranscriptScope<'a> {
    Agent(&'a str),
    Card(&'a str),
}

impl<'a> TranscriptScope<'a> {
    fn scope(self) -> (bool, &'a str) {
        match self {
            Self::Agent(id) => (false, id),
            Self::Card(id) => (true, id),
        }
    }
}

pub async fn list_transcripts_pg(
    pool: &PgPool,
    scope: TranscriptScope<'_>,
    limit: usize,
) -> Result<Vec<TranscriptView>, sqlx::Error> {
    let (card, id) = scope.scope();
    let mut rows = sqlx::query_as::<_, TranscriptView>(
        "WITH chosen AS MATERIALIZED (
            SELECT st.id, st.turn_id, st.session_key, st.channel_id, st.agent_id, st.provider,
                   st.dispatch_id, st.user_message, st.assistant_message, st.events_json,
                   st.duration_ms, st.created_at,
                   td.kanban_card_id, td.parent_dispatch_id, td.title AS dispatch_title,
                   COALESCE(NULLIF(BTRIM(st.agent_id), ''), NULLIF(BTRIM(s.agent_id), ''),
                            td.to_agent_id) AS history_agent
            FROM session_transcripts st
            LEFT JOIN sessions s ON s.session_key = st.session_key
            LEFT JOIN task_dispatches td ON td.id = st.dispatch_id
            WHERE CASE WHEN $1 THEN td.kanban_card_id = $2
                ELSE COALESCE(NULLIF(BTRIM(st.agent_id), ''), NULLIF(BTRIM(s.agent_id), ''),
                              td.to_agent_id) = $2 END
            ORDER BY st.created_at DESC, st.id DESC LIMIT $3
         ), adjacent AS (
            SELECT st.dispatch_id, st.parent_dispatch_id AS peer_id, true AS is_parent
            FROM chosen st WHERE st.parent_dispatch_id IS NOT NULL
            UNION
            SELECT st.dispatch_id, td.id, false
            FROM task_dispatches td JOIN chosen st ON st.dispatch_id = td.parent_dispatch_id
         ), adjacent_dispatches AS (
            SELECT dispatch_id FROM adjacent UNION SELECT peer_id FROM adjacent
         ), observed_turns AS (
            SELECT st.dispatch_id, st.turn_id FROM adjacent_dispatches d
            JOIN session_transcripts st ON d.dispatch_id = st.dispatch_id
            UNION
            SELECT st.dispatch_id, st.turn_id FROM adjacent_dispatches d
            JOIN session_transcripts_archive st ON d.dispatch_id = st.dispatch_id
         ), single_turn AS (
            SELECT dispatch_id, MIN(turn_id) AS turn_id
            FROM observed_turns
            GROUP BY dispatch_id HAVING COUNT(*) = 1
         ), links AS (
            SELECT st.turn_id,
                   MAX(peer.turn_id) FILTER (WHERE adj.is_parent) AS parent_turn_id,
                   ARRAY_AGG(peer.turn_id ORDER BY peer.turn_id)
                       FILTER (WHERE NOT adj.is_parent) AS child_turn_ids
            FROM chosen st
            JOIN single_turn own ON own.turn_id = st.turn_id
            JOIN adjacent adj ON adj.dispatch_id = own.dispatch_id AND adj.peer_id <> own.dispatch_id
            JOIN single_turn other ON other.dispatch_id = adj.peer_id
            JOIN session_transcripts peer ON peer.turn_id = other.turn_id
            JOIN task_dispatches peer_dispatch ON peer_dispatch.id = other.dispatch_id
            WHERE NULLIF(BTRIM(st.agent_id), '') = NULLIF(BTRIM(peer.agent_id), '')
              AND peer_dispatch.kanban_card_id IS NOT DISTINCT FROM st.kanban_card_id
            GROUP BY st.turn_id
         )
         SELECT st.id, st.turn_id, st.session_key, st.channel_id, st.agent_id, st.provider,
                st.dispatch_id, st.kanban_card_id, st.dispatch_title, kc.title AS card_title,
                kc.github_issue_number::BIGINT AS github_issue_number, st.user_message,
                st.assistant_message,
                CASE WHEN t.input_tokens > 0 THEN t.input_tokens END AS input_tokens,
                CASE WHEN t.output_tokens > 0 THEN t.output_tokens END AS output_tokens,
                CASE WHEN t.cache_create_tokens > 0 THEN t.cache_create_tokens END AS cache_create_tokens,
                CASE WHEN t.cache_read_tokens > 0 THEN t.cache_read_tokens END AS cache_read_tokens,
                links.parent_turn_id, links.child_turn_ids, st.events_json AS events,
                st.duration_ms::BIGINT AS duration_ms,
                COALESCE(to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS'), '') AS created_at
         FROM chosen st
         LEFT JOIN kanban_cards kc ON kc.id = st.kanban_card_id
         LEFT JOIN links ON links.turn_id = st.turn_id
         LEFT JOIN turns t ON t.turn_id = st.turn_id AND t.agent_id = st.history_agent
             AND t.channel_id = st.channel_id AND t.provider = st.provider
             AND t.session_key IS NOT DISTINCT FROM st.session_key
             AND t.dispatch_id IS NOT DISTINCT FROM st.dispatch_id
         ORDER BY st.created_at DESC, st.id DESC",
    )
    .bind(card)
    .bind(id)
    .bind(clamp_api_limit(Some(limit)) as i64)
    .fetch_all(pool)
    .await?;
    rows.iter_mut().for_each(|row| project_events(row, card));
    Ok(rows)
}

fn project_events(row: &mut TranscriptView, card: bool) {
    let Some(events) = row.events.as_array_mut() else {
        row.events = Value::Array(Vec::new());
        return;
    };
    let mut model = None;
    let mut cost = None;
    events.retain(Value::is_object);
    for fields in events.iter_mut().filter_map(Value::as_object_mut) {
        let observed_model = fields.remove("model");
        let observed_cost = fields.remove("cost_usd");
        let root = fields.get("parent_span_id").is_none_or(Value::is_null);
        let kind = fields.get("kind").and_then(Value::as_str);
        if root && matches!(kind, Some("assistant" | "result" | "error")) {
            if let Some(value) = observed_model.and_then(model_id) {
                agree(&mut model, value);
            }
            if matches!(kind, Some("result" | "error"))
                && let Some(value) = observed_cost.and_then(cost_usd)
            {
                agree(&mut cost, value);
            }
        }
        if card {
            let reply_text = root
                && matches!(kind, Some("user" | "assistant" | "result"))
                && fields.get("is_error").and_then(Value::as_bool) != Some(true)
                && fields.get("status").and_then(Value::as_str) != Some("error");
            fields.retain(|key, value| match key.as_str() {
                "kind" | "tool_name" | "status" | "span_id" | "parent_span_id" => {
                    value.is_string() || value.is_null()
                }
                "is_error" => value.is_boolean(),
                "content" | "summary" => reply_text && value.is_string(),
                "offset_ms" | "queued_ms" | "waiting_ms" | "exec_ms" | "tokens" => {
                    value.as_u64().is_some() || value.is_null()
                }
                _ => false,
            });
        } else {
            fields.retain(|key, value| {
                !matches!(
                    key.as_str(),
                    "queued_ms" | "waiting_ms" | "exec_ms" | "tokens"
                ) || value.as_u64().is_some()
                    || value.is_null()
            });
        }
    }
    row.model = model.flatten();
    row.cost_usd = cost.flatten();
}

fn agree<T: Eq>(observed: &mut Option<Option<T>>, value: T) {
    match observed {
        None => *observed = Some(Some(value)),
        Some(previous) if previous.as_ref().is_some_and(|previous| *previous != value) => {
            *previous = None;
        }
        Some(_) => {}
    }
}

fn model_id(value: Value) -> Option<String> {
    let id = value.as_str()?.trim();
    (!id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:".contains(&byte)))
    .then(|| id.to_owned())
}

fn cost_usd(value: Value) -> Option<Number> {
    let Value::Number(value) = value else {
        return None;
    };
    value.as_f64().filter(|cost| *cost >= 0.0).map(|_| value)
}
