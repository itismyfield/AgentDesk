use crate::services::stale_turn_reconciler::host_repair::observe_session_host;
use sqlx::PgPool;

pub(super) fn observe_session_host_raw(pool: Option<&PgPool>, key: &str) -> String {
    pool.ok_or_else(|| super::UNAVAILABLE.to_string())
        .and_then(|pool| observe_session_host(pool, key))
        .unwrap_or_else(|error| serde_json::json!({"error":error}))
        .to_string()
}

#[cfg(test)]
#[path = "host_repair_tests.rs"]
mod tests;
