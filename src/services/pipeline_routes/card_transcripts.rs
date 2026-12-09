use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use crate::db::turns::load_turn_token_counts_pg;
use crate::services::transcript_view::TranscriptView;

pub(super) async fn list_card_transcripts_pg(
    pool: &PgPool,
    card_id: &str,
    limit: usize,
) -> Result<Vec<Value>, String> {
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
                to_char(st.created_at, 'YYYY-MM-DD HH24:MI:SS') AS created_at
         FROM session_transcripts st
         JOIN task_dispatches td
           ON td.id = st.dispatch_id
         LEFT JOIN kanban_cards kc
           ON kc.id = td.kanban_card_id
         WHERE td.kanban_card_id = $1
         ORDER BY st.created_at DESC, st.id DESC
         LIMIT $2",
    )
    .bind(card_id)
    .bind(limit as i64)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("query card transcripts failed: {error}"))?;

    let turn_ids = rows
        .iter()
        .map(|row| row.try_get::<&str, _>("turn_id"))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("decode transcript row: {error}"))?;
    let token_counts = load_turn_token_counts_pg(pool, &turn_ids)
        .await
        .map_err(|error| format!("query turn token counts failed: {error}"))?;

    rows.iter()
        .zip(turn_ids)
        .map(|(row, turn_id)| {
            let counts = token_counts.get(turn_id).copied().unwrap_or_default();
            let events_json = row.try_get::<Option<String>, _>("events_json")?;
            let events = events_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default();
            Ok(json!(TranscriptView {
                id: row.try_get("id")?,
                turn_id: turn_id.to_owned(),
                session_key: row.try_get("session_key")?,
                channel_id: row.try_get("channel_id")?,
                agent_id: row.try_get("agent_id")?,
                provider: row.try_get("provider")?,
                dispatch_id: row.try_get("dispatch_id")?,
                kanban_card_id: row.try_get("kanban_card_id")?,
                dispatch_title: row.try_get("title")?,
                card_title: row.try_get("card_title")?,
                github_issue_number: row.try_get("github_issue_number")?,
                user_message: row.try_get("user_message")?,
                assistant_message: row.try_get("assistant_message")?,
                input_tokens: counts.input_tokens,
                output_tokens: counts.output_tokens,
                cache_create_tokens: counts.cache_create_tokens,
                cache_read_tokens: counts.cache_read_tokens,
                events: Value::Array(events),
                duration_ms: row.try_get("duration_ms")?,
                created_at: row.try_get("created_at")?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(|error| format!("decode transcript row: {error}"))
}
