use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};

use crate::utils::api::clamp_api_limit;

pub(super) async fn list_card_transcripts_pg(
    pool: &PgPool,
    card_id: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
    let limit = clamp_api_limit(Some(limit)) as i64;
    let rows = sqlx::query(
        "SELECT st.id::BIGINT AS id,
                st.turn_id,
                st.session_key,
                st.channel_id,
                st.agent_id,
                st.provider,
                st.dispatch_id,
                td.kanban_card_id,
                td.title,
                kc.title AS card_title,
                kc.github_issue_number::BIGINT AS github_issue_number,
                st.user_message,
                st.assistant_message,
                st.events_json::TEXT AS events_json,
                st.duration_ms::BIGINT AS duration_ms,
                NULLIF(GREATEST(t.input_tokens, 0), 0) AS input_tokens,
                NULLIF(GREATEST(t.output_tokens, 0), 0) AS output_tokens,
                to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS') AS created_at
         FROM session_transcripts st
         LEFT JOIN turns t
           ON t.turn_id = st.turn_id
         JOIN task_dispatches td
           ON td.id = st.dispatch_id
         LEFT JOIN kanban_cards kc
           ON kc.id = td.kanban_card_id
         WHERE td.kanban_card_id = $1
         ORDER BY st.created_at DESC, st.id DESC
         LIMIT $2",
    )
    .bind(card_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query card transcripts failed: {error}"))?;

    rows.iter()
        .map(card_transcript_json)
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| format!("decode transcript row: {error}"))
}

fn card_transcript_json(row: &PgRow) -> Result<Value, sqlx::Error> {
    let events_json = row.try_get::<Option<String>, _>("events_json")?;
    let events = events_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    Ok(json!({
        "id": row.try_get::<i64, _>("id")?,
        "turn_id": row.try_get::<String, _>("turn_id")?,
        "session_key": row.try_get::<Option<String>, _>("session_key")?,
        "channel_id": row.try_get::<Option<String>, _>("channel_id")?,
        "agent_id": row.try_get::<Option<String>, _>("agent_id")?,
        "provider": row.try_get::<Option<String>, _>("provider")?,
        "dispatch_id": row.try_get::<Option<String>, _>("dispatch_id")?,
        "kanban_card_id": row.try_get::<Option<String>, _>("kanban_card_id")?,
        "dispatch_title": row.try_get::<Option<String>, _>("title")?,
        "card_title": row.try_get::<Option<String>, _>("card_title")?,
        "github_issue_number": row.try_get::<Option<i64>, _>("github_issue_number")?,
        "user_message": row.try_get::<String, _>("user_message")?,
        "assistant_message": row.try_get::<String, _>("assistant_message")?,
        "events": events,
        "duration_ms": row.try_get::<Option<i64>, _>("duration_ms")?,
        "input_tokens": row.try_get::<Option<i64>, _>("input_tokens")?,
        "output_tokens": row.try_get::<Option<i64>, _>("output_tokens")?,
        "created_at": row.try_get::<String, _>("created_at")?,
    }))
}
