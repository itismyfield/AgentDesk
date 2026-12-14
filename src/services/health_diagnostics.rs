//! DB-backed health diagnostics shared by the health API routes.
//!
//! Every Postgres await here runs under [`ProbedPool`](crate::services::hang_forensics::ProbedPool),
//! so a watchdog kill line can say whether the health handler was inside one.

use serde::Serialize;
use sqlx::{PgPool, Row};

use crate::services::hang_forensics::ProbedPool;

#[derive(Clone, Debug, Serialize)]
pub struct ChannelSessionState {
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub status: Option<String>,
    pub active_dispatch_id: Option<String>,
    pub thread_channel_id: Option<String>,
}

pub async fn probe_server_up(pg_pool: Option<&PgPool>) -> bool {
    let Some(pg_pool) = ProbedPool::wrap(pg_pool) else {
        return false;
    };
    pg_pool
        .probe(
            |pool| sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(pool),
            Result::is_ok,
        )
        .await
        .is_ok()
}

pub async fn load_health_kv_meta(pg_pool: Option<&PgPool>) -> Option<HealthKvMeta> {
    match ProbedPool::wrap(pg_pool) {
        Some(pg_pool) => request_batch::load_health_kv_meta(pg_pool).await,
        None => Some(HealthKvMeta::default()),
    }
}

pub async fn is_recent_cluster_worker(
    pg_pool: Option<&PgPool>,
    instance_id: &str,
    lease_ttl_secs: u64,
) -> bool {
    let Some(pg_pool) = ProbedPool::wrap(pg_pool) else {
        return false;
    };
    let instance_id = instance_id.trim();
    if instance_id.is_empty() {
        return false;
    }
    let ttl_secs = lease_ttl_secs.max(1) as f64;
    pg_pool
        .probe(
            |pool| {
                sqlx::query_scalar::<_, String>(
                    r#"
        SELECT effective_role
          FROM worker_nodes
         WHERE instance_id = $1
           AND last_heartbeat_at >= NOW() - ($2::double precision * INTERVAL '1 second')
        "#,
                )
                .bind(instance_id)
                .bind(ttl_secs)
                .fetch_optional(pool)
            },
            Result::is_ok,
        )
        .await
        .ok()
        .flatten()
        .as_deref()
        == Some("worker")
}

mod request_batch;
mod session_state;
pub use request_batch::{HealthKvMeta, SessionLookups};

pub async fn load_channel_session_state(
    pg_pool: Option<&PgPool>,
    channel_id: u64,
) -> Result<Option<ChannelSessionState>, String> {
    let pool = pg_pool.ok_or_else(|| "postgres pool unavailable".to_string())?;
    let channel_id = channel_id.to_string();
    session_state::load_with(
        sqlx::query(
            "SELECT agent_id, provider, status, active_dispatch_id, thread_channel_id
               FROM sessions
              WHERE thread_channel_id = $1
              ORDER BY last_heartbeat DESC NULLS LAST, id DESC
              LIMIT 1",
        )
        .bind(&channel_id)
        .fetch_optional(pool),
        |row, field| row.try_get::<Option<String>, _>(field),
    )
    .await
}

/// Disconnects the channel's active sessions that hold no dispatch, matching the
/// handler layer's definition of "no live work".
pub async fn mark_channel_sessions_disconnected(
    pg_pool: Option<&PgPool>,
    channel_id: u64,
) -> Result<usize, String> {
    let channel_id = channel_id.to_string();
    if let Some(pool) = pg_pool {
        return sqlx::query(
            "UPDATE sessions
                SET status = 'disconnected',
                    active_dispatch_id = NULL
              WHERE thread_channel_id = $1
                AND status IN ('turn_active', 'working')
                AND COALESCE(btrim(active_dispatch_id), '') = ''",
        )
        .bind(&channel_id)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() as usize)
        .map_err(|error| format!("mark postgres sessions disconnected: {error}"));
    }
    Err("postgres pool unavailable".to_string())
}

/// The mailbox channels of a detail body, as [`enrich_mailbox_sessions`] reads them.
pub fn mailbox_session_channels(json: &serde_json::Value) -> Vec<u64> {
    session_state::mailbox_channels(json)
}

/// The latest session row of every channel in one read.
pub async fn load_mailbox_session_states(
    pg_pool: Option<&PgPool>,
    channels: &[u64],
) -> SessionLookups {
    match ProbedPool::wrap(pg_pool) {
        Some(pg_pool) => request_batch::load_channel_session_states(pg_pool, channels).await,
        None => channels
            .iter()
            .map(|channel| (*channel, Err("postgres pool unavailable".to_string())))
            .collect(),
    }
}

/// One health request's session lookups; `not_started` when the deadline passed before they began.
pub struct MailboxSessions {
    pub lookups: SessionLookups,
    pub not_started: bool,
}

/// Writes each mailbox row's session fields, or its `session_lookup_error`, from `sessions`.
pub async fn enrich_mailbox_sessions(json: &mut serde_json::Value, sessions: &MailboxSessions) {
    let cause = sessions.not_started.then_some("not_started");
    session_state::enrich_with(json, cause, |channel_id| {
        std::future::ready(
            sessions
                .lookups
                .get(&channel_id)
                .cloned()
                .unwrap_or_else(|| Err("session lookup missing for channel".to_string())),
        )
    })
    .await;
}

#[cfg(test)]
mod tests {
    use crate::services::hang_forensics;

    /// A pool that never connects: port 1 refuses instantly and the short
    /// `acquire_timeout` bounds sqlx's retries, so every await fails fast in its bracket.
    fn unreachable_pool() -> sqlx::PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(std::time::Duration::from_millis(150))
            .connect_lazy("postgres://127.0.0.1:1/agentdesk_forensics_probe")
            .expect("a lazy pool never connects at construction")
    }

    /// `ProbedPool` makes a missing bracket a compile error; this pins that each
    /// bracket runs, records once per await, and leaks no in-flight slot.
    #[test]
    fn every_health_path_database_await_is_bracketed() {
        adk_test_support::test_support::serial_runtime::run(
            hang_forensics::counter_test_lock,
            async {
                let pool = unreachable_pool();

                macro_rules! assert_bracketed {
                    ($label:expr, $expected:expr, $call:expr) => {{
                        let before = hang_forensics::snapshot();
                        let _ = $call.await;
                        let after = hang_forensics::snapshot();
                        assert_eq!(
                            after.db_probes_started - before.db_probes_started,
                            $expected,
                            "{} must bracket exactly {} database await(s)",
                            $label,
                            $expected
                        );
                        assert_eq!(
                            after.db_probes_failed - before.db_probes_failed,
                            $expected,
                            "{} awaits an unreachable database, so every bracketed await \
                         must be recorded as a failed probe",
                            $label
                        );
                        assert_eq!(
                            after.db_in_flight, before.db_in_flight,
                            "{} must not leak an in-flight slot",
                            $label
                        );
                    }};
                }

                // The `GET /api/health` path from the module table.
                assert_bracketed!("probe_server_up", 1, super::probe_server_up(Some(&pool)));
                assert_bracketed!(
                    "load_health_kv_meta",
                    1,
                    super::load_health_kv_meta(Some(&pool))
                );
                assert_bracketed!(
                    "load_mailbox_session_states",
                    1,
                    super::load_mailbox_session_states(Some(&pool), &[7, 7, 8])
                );
                assert_bracketed!(
                    "is_recent_cluster_worker",
                    1,
                    super::is_recent_cluster_worker(Some(&pool), "node-1", 30)
                );
            },
        );
    }

    /// A stuck probe must be visible while it is stuck, not only on completion.
    #[test]
    fn a_pending_health_await_is_visible_as_in_flight() {
        adk_test_support::test_support::serial_runtime::run(
            hang_forensics::counter_test_lock,
            async {
                let pool = unreachable_pool();

                let before = hang_forensics::snapshot();
                // Boxed, not `pin!`ed: dropping a `Pin<&mut _>` would drop only the
                // pointer, not the future.
                let mut probe = Box::pin(super::probe_server_up(Some(&pool)));
                tokio::select! {
                    biased;
                    _ = &mut probe => panic!("an unreachable pool must not answer within 20ms"),
                    () = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
                }

                let during = hang_forensics::snapshot();
                assert_eq!(
                    during.db_in_flight,
                    before.db_in_flight + 1,
                    "a health await that has not returned must read as in flight"
                );

                drop(probe);
                let after = hang_forensics::snapshot();
                assert_eq!(
                    after.db_in_flight, before.db_in_flight,
                    "a cancelled health await must not leak an in-flight slot"
                );
            },
        );
    }

    #[tokio::test]
    async fn diagnostics_without_pg_pool_stay_safe() {
        assert!(!super::probe_server_up(None).await);
        assert!(!super::is_recent_cluster_worker(None, "node-1", 30).await);
    }
}
