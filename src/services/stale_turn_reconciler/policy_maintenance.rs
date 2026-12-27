use std::collections::HashSet;

use sqlx::{PgPool, Row, postgres::PgRow};

use crate::db::postgres::shared_config;

const WORKING_GRACE_MINUTES: i32 = 10;
const DEADLOCK_SCAN_MINUTES: i32 = 30;
const DEADLOCK_SCAN_LIMIT: i32 = 50;
const HISTORY_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub async fn maintain_policy_sessions_pg(pool: &PgPool) -> Result<(), String> {
    shared_config::delete_fresh_deadlock_checks(pool, DEADLOCK_SCAN_MINUTES)
        .await
        .map_err(|error| format!("clear fresh-session deadlock counters: {error}"))?;

    let mut warned = HashSet::new();
    let mut warn_deferred = |row: PgRow| {
        let key = row.try_get::<String, _>("session_key").ok();
        if !warned.insert(key.clone()) {
            return;
        }
        let reason = if key.as_deref().is_none_or(|key| key.trim().is_empty()) {
            "session_missing"
        } else {
            "no_terminal_host_witness"
        };
        let key = key.as_deref().unwrap_or("null");
        tracing::warn!(target: "policy", "[deadlock] Session host unknown ({reason}); deferring {key}");
    };

    let working = sqlx::query(
        "SELECT session_key
         FROM sessions
         WHERE status IN ('turn_active', 'working')
           AND last_heartbeat < NOW() - ($1::int * INTERVAL '1 minute')
         ORDER BY last_heartbeat ASC",
    )
    .bind(WORKING_GRACE_MINUTES)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list stale working sessions: {error}"))?;
    working.into_iter().for_each(&mut warn_deferred);

    let deadlocks = sqlx::query(
        "SELECT session_key
         FROM sessions
         WHERE status IN ('turn_active', 'working')
           AND session_key NOT LIKE '%deadlock-manager%'
           AND last_heartbeat < NOW() - ($1::int * INTERVAL '1 minute')
         ORDER BY last_heartbeat ASC
         LIMIT $2",
    )
    .bind(DEADLOCK_SCAN_MINUTES)
    .bind(DEADLOCK_SCAN_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("list deadlock candidates: {error}"))?;
    deadlocks.into_iter().for_each(warn_deferred);

    shared_config::delete_inactive_deadlock_checks(pool)
        .await
        .map_err(|error| format!("cleanup inactive deadlock counters: {error}"))?;
    let cutoff_ms = chrono::Utc::now().timestamp_millis() - HISTORY_RETENTION_MS;
    shared_config::delete_deadlock_history_before(pool, cutoff_ms)
        .await
        .map_err(|error| format!("cleanup deadlock history before {cutoff_ms}: {error}"))
}
