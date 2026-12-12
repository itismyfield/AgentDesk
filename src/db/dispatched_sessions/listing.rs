use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder, Row};

#[derive(Debug, Clone, FromRow)]
pub struct DispatchedSessionSnapshot {
    pub id: i64,
    pub session_key: Option<String>,
    pub instance_id: Option<String>,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub status: Option<String>,
    pub active_dispatch_id: Option<String>,
    pub model: Option<String>,
    pub tokens: i64,
    pub cwd: Option<String>,
    pub last_heartbeat: Option<DateTime<Utc>>,
    pub session_info: Option<String>,
    pub sprite_number: Option<i64>,
    pub avatar_emoji: Option<String>,
    pub thread_channel_id: Option<String>,
    pub dispatch_thread_id: Option<String>,
    pub dispatch_type: Option<String>,
    pub dispatch_row_status: Option<String>,
    pub dispatch_created_at: Option<DateTime<Utc>>,
    pub dispatch_sent_at: Option<DateTime<Utc>>,
    pub auto_queue_entry_id: Option<String>,
    pub auto_queue_run_id: Option<String>,
    pub auto_queue_slot_index: Option<i64>,
    pub auto_queue_thread_group: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SessionListingMode {
    Dispatched,
    IncludeMerged,
    Live,
}

pub async fn list_dispatched_session_snapshots_pg(
    pool: &PgPool,
    mode: SessionListingMode,
) -> Result<Vec<DispatchedSessionSnapshot>, String> {
    let filter = match mode {
        SessionListingMode::Dispatched => " WHERE s.active_dispatch_id IS NOT NULL",
        SessionListingMode::IncludeMerged => "",
        SessionListingMode::Live => {
            " WHERE COALESCE(LOWER(BTRIM(s.status)), '') NOT IN ('aborted', 'disconnected')"
        }
    };
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT
            s.id,
            s.session_key,
            s.instance_id,
            s.agent_id,
            s.provider,
            s.status,
            s.active_dispatch_id,
            s.model,
            s.tokens,
            s.cwd,
            s.last_heartbeat,
            s.session_info,
            a.sprite_number,
            a.avatar_emoji,
            s.thread_channel_id,
            td.thread_id AS dispatch_thread_id,
            td.dispatch_type AS dispatch_type,
            td.status AS dispatch_row_status,
            td.created_at AS dispatch_created_at,
            sent_evt.sent_at AS dispatch_sent_at,
            aqe.id AS auto_queue_entry_id,
            aqe.run_id AS auto_queue_run_id,
            aqe.slot_index::BIGINT AS auto_queue_slot_index,
            aqe.thread_group::BIGINT AS auto_queue_thread_group
         FROM sessions s
         LEFT JOIN agents a ON s.agent_id = a.id
         LEFT JOIN task_dispatches td ON td.id = s.active_dispatch_id
         LEFT JOIN LATERAL (
            SELECT MIN(created_at) AS sent_at
            FROM dispatch_delivery_events
            WHERE dispatch_id = s.active_dispatch_id AND status = 'sent'
         ) sent_evt ON TRUE
         LEFT JOIN LATERAL (
            SELECT id, run_id, slot_index, thread_group
            FROM auto_queue_entries
            WHERE dispatch_id = s.active_dispatch_id
            ORDER BY created_at DESC, id ASC
            LIMIT 1
         ) aqe ON TRUE",
    );

    let rows = query
        .push(filter)
        .push(" ORDER BY s.id")
        .build()
        .fetch_all(pool)
        .await
        .map_err(|error| format!("list postgres sessions: {error}"))?;

    rows.into_iter()
        .map(|row| {
            DispatchedSessionSnapshot::from_row(&row).map_err(|error| {
                let Ok(id) = row.try_get::<i64, _>("id") else {
                    return format!("decode postgres session id: {error}");
                };
                let field = match &error {
                    sqlx::Error::ColumnDecode { index, .. } => index.trim_matches('"'),
                    sqlx::Error::ColumnNotFound(name) => name.as_str(),
                    _ => return format!("decode postgres session {id}: {error}"),
                };
                format!("decode postgres {field} for session {id}: {error}")
            })
        })
        .collect()
}
