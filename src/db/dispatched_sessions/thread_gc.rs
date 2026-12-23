//! Candidate reads and conditional writes for stale session cleanup.

use sqlx::{PgPool, Row};

use super::hosted_execution::{CleanupRow, ROUTINE_THREAD_PROVENANCE, UNOCCUPIED};

const STALE: &str = "s.thread_channel_id IS NOT NULL
    AND COALESCE(s.last_heartbeat, s.created_at) < NOW() - INTERVAL '1 hour'";

const EXACT: &str = "s.id = $1 AND s.hosted_execution::TEXT IS NOT DISTINCT FROM $2::JSONB::TEXT
    AND s.provider IS NOT DISTINCT FROM $3 AND s.identity_kind IS NOT DISTINCT FROM $4
    AND s.discord_token_hash IS NOT DISTINCT FROM $5 AND s.channel_id IS NOT DISTINCT FROM $6
    AND s.session_key IS NOT DISTINCT FROM $7 AND agentdesk_hosted_execution_deletable(s.hosted_execution)";

fn retain_routine_resume_selector() -> String {
    format!(
        "(
        s.hosted_execution->>'state' = 'retired'
        AND COALESCE(s.last_heartbeat, s.created_at) >= NOW() - INTERVAL '7 days'
        AND (NULLIF(BTRIM(s.claude_session_id), '') IS NOT NULL
             OR NULLIF(BTRIM(s.raw_provider_session_id), '') IS NOT NULL)
        AND {ROUTINE_THREAD_PROVENANCE}
    ) IS TRUE"
    )
}

pub async fn load_stale_thread_cleanup_rows_pg(
    pool: &PgPool,
) -> Result<Vec<(CleanupRow, bool)>, sqlx::Error> {
    let query = format!(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.hosted_execution, {} AS retained,
                ARRAY(SELECT a.session_key FROM session_key_aliases a
                      WHERE a.session_id = s.id) AS aliases
         FROM sessions s
         WHERE {STALE} AND {UNOCCUPIED} AND s.hosted_execution->'ownership' IS NULL",
        retain_routine_resume_selector(),
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(query))
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| Ok((CleanupRow::read(row)?, row.try_get("retained")?)))
        .collect()
}

pub async fn child_retirement_is_current_pg(
    pool: &PgPool,
    thread: &str,
    row: &CleanupRow,
    retained: bool,
) -> Result<bool, sqlx::Error> {
    let query = format!(
        "SELECT CASE WHEN $9 THEN COUNT(*) = 1 AND bool_and(({STALE} AND {UNOCCUPIED} AND {EXACT} AND {}) IS TRUE)
                     ELSE COUNT(*) = 0 END
         FROM sessions s WHERE s.thread_channel_id = $8",
        retain_routine_resume_selector(),
    );
    let read = sqlx::query(sqlx::AssertSqlSafe(query)).bind(row.id);
    row.bind_recheck(read)
        .bind(thread)
        .bind(retained)
        .fetch_one(pool)
        .await?
        .try_get(0)
}

pub async fn delete_stale_thread_cleanup_row_pg(
    pool: &PgPool,
    row: &CleanupRow,
) -> Result<bool, sqlx::Error> {
    let query = format!(
        "DELETE FROM sessions s
             WHERE {STALE} AND {UNOCCUPIED} AND {EXACT} AND NOT ({})",
        retain_routine_resume_selector(),
    );
    let delete = sqlx::query(sqlx::AssertSqlSafe(query)).bind(row.id);
    row.bind_recheck(delete)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() > 0)
}

#[derive(sqlx::FromRow)]
pub struct StaleFixedWorkingSession {
    pub session_key: String,
    pub active_dispatch_id: Option<String>,
    pub provider: Option<String>,
}

pub async fn load_stale_fixed_working_sessions_pg(pool: &PgPool) -> Vec<StaleFixedWorkingSession> {
    sqlx::query_as::<_, StaleFixedWorkingSession>(
        "SELECT session_key, active_dispatch_id, provider FROM sessions \
         WHERE thread_channel_id IS NULL AND hosted_execution IS NULL AND COALESCE(active_children, 0) = 0 \
           AND status IN ('working', 'turn_active') AND COALESCE(last_heartbeat, created_at) < NOW() - INTERVAL '6 hours'",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| {
        tracing::warn!("[dispatched-sessions] gc_stale_fixed_working_sessions: {error}");
        Vec::new()
    })
}

/// First confirm local host ownership, cleared caller occupancy, session death, and that any provider in the key matches the row.
pub async fn disconnect_stale_fixed_working_session_pg(
    pool: &PgPool,
    key: &str,
    dispatch_id: Option<&str>,
) -> usize {
    let Ok(result) = sqlx::query(
        "UPDATE sessions SET status = 'disconnected', active_dispatch_id = NULL \
         WHERE session_key = $1 AND thread_channel_id IS NULL AND hosted_execution IS NULL \
           AND COALESCE(active_children, 0) = 0 AND status IN ('working', 'turn_active') \
           AND active_dispatch_id IS NOT DISTINCT FROM $2 AND COALESCE(last_heartbeat, created_at) < NOW() - INTERVAL '6 hours'",
    )
    .bind(key)
    .bind(dispatch_id)
    .execute(pool)
    .await
    .inspect_err(|error| tracing::warn!("[dispatched-sessions] gc disconnect {key}: {error}"))
    else {
        return 0;
    };
    result.rows_affected() as usize
}
