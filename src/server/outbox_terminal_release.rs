use sqlx::PgPool;

use super::PendingMessageOutboxRow;

pub(super) async fn release_session(
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
    error_text: &str,
) {
    // Release only terminal turn-delivery rows, and only while the session
    // still points at this row (no newer turn has taken the channel).
    if !is_terminal_turn_delivery_outbox_source(&row.source) {
        return;
    }
    let Some(channel_id_str) = row.target.strip_prefix("channel:") else {
        return;
    };
    let released_sessions =
        match release_session_for_terminal_outbox_failure(pg_pool, channel_id_str, row.id).await {
            Ok(count) => count,
            Err(error) => {
                tracing::warn!(
                    target: "agentdesk::server",
                    "[outbox] failed to release session for channel {} after msg {} failure: {}",
                    channel_id_str,
                    row.id,
                    error,
                );
                0
            }
        };
    tracing::warn!(
        target: "agentdesk::server",
        "[outbox] ❌ permanent delivery failure for channel {} (msg {}, released_sessions={}): {}",
        channel_id_str,
        row.id,
        released_sessions,
        error_text,
    );
}

pub(super) fn is_terminal_turn_delivery_outbox_source(source: &str) -> bool {
    matches!(source, "headless_turn" | "turn_bridge_tmux_handoff")
}

#[cfg(test)]
pub(super) fn session_can_be_released_for_terminal_outbox_failure(
    session_key: Option<&str>,
    failed_outbox_session_key: Option<&str>,
    active_turn_delivery_outbox_id: Option<i64>,
    failed_outbox_id: i64,
) -> bool {
    let session_key_matches = match failed_outbox_session_key
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(failed_session_key) => session_key == Some(failed_session_key),
        None => true,
    };

    session_key_matches && active_turn_delivery_outbox_id == Some(failed_outbox_id)
}

async fn release_session_for_terminal_outbox_failure(
    pg_pool: &PgPool,
    channel_id_str: &str,
    outbox_id: i64,
) -> Result<u64, sqlx::Error> {
    // Keep these predicates in sync with
    // `session_can_be_released_for_terminal_outbox_failure`.
    let result = sqlx::query(
        "WITH lock_guard AS (
            SELECT pg_advisory_xact_lock(1752, hashtext($1))
         ),
         failed_outbox AS (
            SELECT id, session_key
              FROM message_outbox
             WHERE id = $2
         )
         UPDATE sessions
            SET status = 'idle',
                active_turn_delivery_outbox_id = NULL
           FROM failed_outbox, lock_guard
          WHERE sessions.thread_channel_id = $1
            AND sessions.status IN ('turn_active', 'working')
            AND sessions.active_turn_delivery_outbox_id = failed_outbox.id
            AND (
                failed_outbox.session_key IS NULL
                OR failed_outbox.session_key = ''
                OR sessions.session_key = failed_outbox.session_key
            )",
    )
    .bind(channel_id_str)
    .bind(outbox_id)
    .execute(pg_pool)
    .await?;

    Ok(result.rows_affected())
}
