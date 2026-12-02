//! Stale thread cleanup snapshots and conditional deletes; observations belong to services.

use sqlx::PgPool;

use super::hosted_execution::CleanupRow;
use crate::db::session_agent_resolution::parse_thread_channel_id_from_session_key;

async fn backfill_legacy_thread_channel_ids_pg(pool: &PgPool) -> usize {
    let session_keys = match sqlx::query_scalar::<_, String>(
        "SELECT session_key
         FROM sessions
         WHERE thread_channel_id IS NULL",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                "[dispatched-sessions] backfill_legacy_thread_channel_ids_pg: failed to load session keys: {error}"
            );
            return 0;
        }
    };

    let mut updated = 0usize;
    for session_key in session_keys {
        let Some(thread_channel_id) = parse_thread_channel_id_from_session_key(&session_key) else {
            continue;
        };

        match sqlx::query(
            "UPDATE sessions
             SET thread_channel_id = $1
             WHERE session_key = $2
               AND thread_channel_id IS NULL",
        )
        .bind(&thread_channel_id)
        .bind(&session_key)
        .execute(pool)
        .await
        {
            Ok(result) => updated += result.rows_affected() as usize,
            Err(error) => tracing::warn!(
                "[dispatched-sessions] backfill_legacy_thread_channel_ids_pg: failed to update {}: {}",
                session_key,
                error
            ),
        }
    }

    updated
}

pub async fn load_stale_thread_cleanup_rows_pg(
    pool: &PgPool,
) -> Result<Vec<CleanupRow>, sqlx::Error> {
    let _ = backfill_legacy_thread_channel_ids_pg(pool).await;
    sqlx::query(
        "SELECT s.id, s.session_key, s.provider, s.identity_kind, s.discord_token_hash,
                s.channel_id, s.hosted_execution,
                ARRAY(SELECT a.session_key FROM session_key_aliases a
                      WHERE a.session_id = s.id) AS aliases
         FROM sessions s
         WHERE s.thread_channel_id IS NOT NULL
           AND s.status IN ('idle', 'disconnected', 'aborted')
           AND s.active_dispatch_id IS NULL
           AND COALESCE(s.active_children, 0) = 0
           AND COALESCE(s.last_heartbeat, s.created_at) < NOW() - INTERVAL '1 hour'",
    )
    .fetch_all(pool)
    .await
    .and_then(|rows| {
        rows.iter()
            .map(CleanupRow::read)
            .collect::<Result<Vec<_>, _>>()
    })
}

/// Whether any session row still names `thread_channel_id`: a successor or another provider's
/// session of the same thread.
pub async fn thread_session_exists_pg(
    pool: &PgPool,
    thread_channel_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE thread_channel_id = $1)")
        .bind(thread_channel_id)
        .fetch_one(pool)
        .await
}

pub async fn delete_stale_thread_cleanup_row_pg(
    pool: &PgPool,
    row: &CleanupRow,
) -> Result<bool, sqlx::Error> {
    let delete = sqlx::query(
        "DELETE FROM sessions
             WHERE id = $1
               AND thread_channel_id IS NOT NULL
               AND status IN ('idle', 'disconnected', 'aborted')
               AND active_dispatch_id IS NULL
               AND COALESCE(active_children, 0) = 0
               AND COALESCE(last_heartbeat, created_at) < NOW() - INTERVAL '1 hour'
               AND hosted_execution::TEXT IS NOT DISTINCT FROM $2::JSONB::TEXT
               AND provider IS NOT DISTINCT FROM $3 AND identity_kind IS NOT DISTINCT FROM $4
               AND discord_token_hash IS NOT DISTINCT FROM $5
               AND channel_id IS NOT DISTINCT FROM $6 AND session_key IS NOT DISTINCT FROM $7
               AND agentdesk_hosted_execution_deletable(hosted_execution)
               AND NOT EXISTS (
                   SELECT 1 FROM sessions child
                   WHERE child.parent_session_id = sessions.id AND child.closed_at IS NULL
               )",
    )
    .bind(row.id);
    row.bind_recheck(delete)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() > 0)
}

/// Disconnect local stale fixed-channel working sessions confirmed dead by host
/// ownership, host/process/tmux liveness, and caller occupancy checks.
pub async fn gc_stale_fixed_working_sessions_filtered_pg(
    pool: &PgPool,
    mut allow: impl FnMut(Option<&str>, &str) -> bool,
) -> usize {
    use crate::domain::host_observation::{HostKind, HostKindMarker};
    use crate::services::session_host::{HostLiveness, HostSessionRef, host_for};
    let rows = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT session_key, active_dispatch_id, provider FROM sessions \
         WHERE thread_channel_id IS NULL AND hosted_execution IS NULL AND COALESCE(active_children, 0) = 0 \
           AND status IN ('working', 'turn_active') AND COALESCE(last_heartbeat, created_at) < NOW() - INTERVAL '6 hours'",
    )
    .fetch_all(pool).await
    .unwrap_or_else(|e| { tracing::warn!("[dispatched-sessions] gc_stale_fixed_working_sessions: {e}"); Vec::new() });
    let host = crate::services::platform::session_host_label();
    let mut cleared = 0;
    for (key, dispatch_id, provider) in rows {
        let Some(id) = crate::domain::session_identity::SessionIdentity::parse(&key) else {
            continue;
        };
        let pk = id.provider_from_key.as_deref();
        if id.host != host
            || pk.is_some_and(|p| provider.as_deref() != Some(p))
            || !allow(provider.as_deref(), &id.tmux_name)
        {
            continue;
        }
        let tmux = id.tmux_name;
        let dead = tokio::task::spawn_blocking(move || {
            let m = crate::services::tmux_common::host_marker::read_host_kind_marker(&tmux);
            matches!(
                m,
                HostKindMarker::Absent | HostKindMarker::Known(HostKind::Tmux | HostKind::Process)
            ) && !crate::services::session_backend::process_session_is_alive(&tmux)
                && host_for(HostKind::Tmux).liveness(HostSessionRef::tmux(&tmux))
                    == HostLiveness::DeadOrAbsent
        })
        .await
        .unwrap_or(false);
        if !dead {
            continue;
        }
        let Ok(r) = sqlx::query(
            "UPDATE sessions SET status = 'disconnected', active_dispatch_id = NULL \
             WHERE session_key = $1 AND thread_channel_id IS NULL AND hosted_execution IS NULL \
               AND COALESCE(active_children, 0) = 0 AND status IN ('working', 'turn_active') \
               AND active_dispatch_id IS NOT DISTINCT FROM $2 AND COALESCE(last_heartbeat, created_at) < NOW() - INTERVAL '6 hours'",
        ).bind(&key).bind(&dispatch_id).execute(pool).await
            .inspect_err(|e| tracing::warn!("[dispatched-sessions] gc disconnect {key}: {e}"))
        else { continue };
        if r.rows_affected() == 0 {
            continue;
        }
        cleared += r.rows_affected() as usize;
        if let Some(id) = dispatch_id {
            let _ = sqlx::query(
                "UPDATE task_dispatches SET status = 'failed', updated_at = NOW(), \
                 last_stuck_alert_at = NULL, completed_at = COALESCE(completed_at, NOW()) \
                 WHERE id = $1 AND status IN ('pending', 'dispatched')",
            )
            .bind(&id)
            .execute(pool)
            .await
            .inspect_err(|e| tracing::warn!("[dispatched-sessions] gc fail dispatch {id}: {e}"));
        }
    }
    cleared
}
