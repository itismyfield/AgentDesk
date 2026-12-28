use sqlx::{AssertSqlSafe, PgPool, Row};

use super::hosted_execution::{CleanupRow, ROUTINE_THREAD_PROVENANCE, UNOCCUPIED};
use crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL;

const STALE: &str = "s.thread_channel_id IS NOT NULL
    AND COALESCE(s.last_heartbeat, s.created_at) < NOW() - INTERVAL '1 hour'";

const EXACT: &str = "s.id = $1::BIGINT AND s.thread_channel_id = $8::TEXT AND s.hosted_execution::TEXT IS NOT DISTINCT FROM $2::JSONB::TEXT
    AND s.provider IS NOT DISTINCT FROM $3 AND s.identity_kind IS NOT DISTINCT FROM $4
    AND s.discord_token_hash IS NOT DISTINCT FROM $5 AND s.channel_id IS NOT DISTINCT FROM $6
    AND s.session_key IS NOT DISTINCT FROM $7 AND agentdesk_hosted_execution_deletable(s.hosted_execution)";

fn retain_resume_selector() -> String {
    format!(
        "(
        (s.hosted_execution IS NULL AND s.status = 'disconnected')
        OR (s.hosted_execution->>'state' = 'retired'
        AND (NULLIF(BTRIM(s.claude_session_id), '') IS NOT NULL
             OR NULLIF(BTRIM(s.raw_provider_session_id), '') IS NOT NULL)
        AND (COALESCE(s.last_heartbeat, s.created_at) >= NOW() - INTERVAL '7 days'
             OR {ROUTINE_THREAD_PROVENANCE} IS NOT TRUE))
    ) IS TRUE"
    )
}

pub async fn load_stale_thread_cleanup_rows_pg(
    pool: &PgPool,
) -> Result<Vec<(CleanupRow, bool)>, sqlx::Error> {
    let query = format!(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.thread_channel_id, s.hosted_execution, {} AS retained,
                ARRAY(SELECT a.session_key FROM session_key_aliases a
                      WHERE a.session_id = s.id) AS aliases
         FROM sessions s
         WHERE {STALE} AND {UNOCCUPIED} AND s.hosted_execution->'ownership' IS NULL",
        retain_resume_selector(),
    );
    let rows = sqlx::query(AssertSqlSafe(query)).fetch_all(pool).await?;
    rows.iter()
        .map(|row| Ok((CleanupRow::read(row)?, row.try_get("retained")?)))
        .collect()
}

pub async fn child_retirement_is_current_pg(
    pool: &PgPool,
    thread: &str,
    retained: Option<&CleanupRow>,
) -> Result<bool, sqlx::Error> {
    let (thread_param, matches) = match retained {
        Some(_) => (
            "$8::TEXT",
            format!(
                "COUNT(*) = 1 AND bool_and(({STALE} AND {UNOCCUPIED} AND {EXACT} AND {}) IS TRUE)",
                retain_resume_selector()
            ),
        ),
        None => ("$1::TEXT", "COUNT(*) = 0".to_owned()),
    };
    let query = format!(
        "SELECT {matches}
           AND NOT EXISTS (SELECT 1 FROM intake_outbox WHERE channel_id = {thread_param}
               AND (status IN ({INTAKE_OUTBOX_OPEN_STATUSES_SQL}) OR routing_state = 'held'))
           AND NOT EXISTS (SELECT 1 FROM external_threads WHERE thread_id = {thread_param}
               AND (bind_state IS DISTINCT FROM 'managed' OR release_requested))
         FROM sessions s WHERE s.thread_channel_id = {thread_param} OR s.channel_id = {thread_param}"
    );
    let mut read = sqlx::query(AssertSqlSafe(query));
    if let Some(row) = retained {
        read = row.bind_recheck(read.bind(row.id));
    }
    read.bind(thread).fetch_one(pool).await?.try_get(0)
}

pub async fn delete_stale_thread_cleanup_row_pg(
    pool: &PgPool,
    row: &CleanupRow,
) -> Result<bool, sqlx::Error> {
    let query = format!(
        "DELETE FROM sessions s
             WHERE {STALE} AND {UNOCCUPIED} AND {EXACT} AND NOT ({})",
        retain_resume_selector(),
    );
    let delete = sqlx::query(AssertSqlSafe(query)).bind(row.id);
    row.bind_recheck(delete)
        .bind(row.thread_channel_id.as_deref())
        .execute(pool)
        .await
        .map(|result| result.rows_affected() > 0)
}
