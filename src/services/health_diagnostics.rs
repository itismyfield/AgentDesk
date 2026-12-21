//! DB-backed health diagnostics shared by the health API routes.
//!
//! Every Postgres await here runs under [`ProbedPool`](crate::services::hang_forensics::ProbedPool),
//! so a watchdog kill line can say whether the health handler was inside one.

use std::collections::HashMap;
use std::future::Future;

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

/// `None` when the read failed, so an unknown override is not mistaken for an absent one.
pub async fn load_health_kv_meta(pg_pool: Option<&PgPool>) -> Option<HealthKvMeta> {
    let Some(probed) = ProbedPool::wrap(pg_pool) else {
        return Some(HealthKvMeta::default());
    };
    let keys = [CONFIG_AUDIT_KEY, RUNTIME_CONFIG_KEY];
    let rows = probed
        .probe(
            |pool| sqlx::query(HEALTH_KV_QUERY).bind(&keys[..]).fetch_all(pool),
            Result::is_ok,
        )
        .await
        .ok()?;
    let mut values = HashMap::new();
    for row in rows {
        if let (Ok(key), Ok(Some(raw))) = (
            row.try_get::<String, _>("key"),
            row.try_get::<Option<String>, _>("value"),
        ) {
            values.insert(key, raw);
        }
    }
    let parsed = |key: &str| {
        values
            .get(key)
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    };
    Some(HealthKvMeta {
        config_audit: parsed(CONFIG_AUDIT_KEY),
        runtime_config: parsed(RUNTIME_CONFIG_KEY),
    })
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

const HEALTH_KV_QUERY: &str = "SELECT key, value FROM kv_meta WHERE key = ANY($1)";

/// The latest row per channel, in the single-channel lookup's order.
const MAILBOX_SESSIONS_QUERY: &str = "SELECT DISTINCT ON (thread_channel_id)
            thread_channel_id, agent_id, provider, status, active_dispatch_id
       FROM sessions
      WHERE thread_channel_id = ANY($1::text[])
      ORDER BY thread_channel_id, last_heartbeat DESC NULLS LAST, id DESC";

const CONFIG_AUDIT_KEY: &str = "config_audit_report";
const RUNTIME_CONFIG_KEY: &str = "runtime-config";

/// Per-channel session lookups; `Err` is a failed measurement, `Ok(None)` a channel with no row.
pub type SessionLookups = HashMap<u64, Result<Option<ChannelSessionState>, String>>;

/// The kv_meta values health reads; a missing, NULL or unparsable value is `None`.
#[derive(Debug, Default)]
pub struct HealthKvMeta {
    pub config_audit: Option<serde_json::Value>,
    pub(crate) runtime_config: Option<serde_json::Value>,
}

impl HealthKvMeta {
    /// The dispatch-gate enabled and danger overrides persisted in `runtime-config`.
    pub fn dispatch_gate_overrides(&self) -> (Option<bool>, Option<u64>) {
        let (enabled, danger, _stale) =
            crate::services::provider_usage::policy::persisted_runtime_overrides(
                self.runtime_config.as_ref(),
            );
        (enabled, danger)
    }
}

pub async fn load_channel_session_state(
    pg_pool: Option<&PgPool>,
    channel_id: u64,
) -> Result<Option<ChannelSessionState>, String> {
    let pool = pg_pool.ok_or_else(|| "postgres pool unavailable".to_string())?;
    let channel_id = channel_id.to_string();
    load_session_with(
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
    json.get("mailboxes")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|mailbox| mailbox.get("channel_id")?.as_u64())
        .collect()
}

/// The latest session row of every channel in one read.
pub async fn load_mailbox_session_states(
    pg_pool: Option<&PgPool>,
    channels: &[u64],
) -> SessionLookups {
    let Some(probed) = ProbedPool::wrap(pg_pool) else {
        return channels
            .iter()
            .map(|channel| (*channel, Err("postgres pool unavailable".to_string())))
            .collect();
    };
    let mut keys: Vec<String> = channels.iter().map(u64::to_string).collect();
    keys.sort();
    keys.dedup();
    let rows = probed
        .probe(
            |pool| {
                sqlx::query(MAILBOX_SESSIONS_QUERY)
                    .bind(&keys)
                    .fetch_all(pool)
            },
            Result::is_ok,
        )
        .await
        .map_err(|error| format!("query channel sessions: {error}"));
    map_session_rows(channels, rows, |row: &sqlx::postgres::PgRow, field| {
        row.try_get::<Option<String>, _>(field)
    })
}

/// One health request's session lookups; `not_started` when the deadline passed before they began.
pub struct MailboxSessions {
    pub lookups: SessionLookups,
    pub not_started: bool,
}

/// Writes each mailbox row's session fields, or its `session_lookup_error`, from `sessions`.
pub async fn enrich_mailbox_sessions(json: &mut serde_json::Value, sessions: &MailboxSessions) {
    let cause = sessions.not_started.then_some("not_started");
    enrich_with(json, cause, |channel_id| {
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

/// A query error fails every channel; a row that fails to decode fails only its channel, or
/// every channel without a decoded row when its channel column itself is unreadable.
fn map_session_rows<R>(
    channels: &[u64],
    rows: Result<Vec<R>, String>,
    read: impl Fn(&R, &str) -> Result<Option<String>, sqlx::Error>,
) -> SessionLookups {
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            return channels
                .iter()
                .map(|channel| (*channel, Err(error.clone())))
                .collect();
        }
    };
    let mut found = HashMap::new();
    let mut unattributed = None;
    for row in &rows {
        match read(row, "thread_channel_id") {
            Ok(Some(key)) => {
                found.insert(key, decode_session(row, &read));
            }
            Ok(None) => {}
            Err(error) => {
                unattributed = Some(format!("decode session thread_channel_id: {error}"));
            }
        }
    }
    channels
        .iter()
        .map(|channel| {
            let lookup = match found.get(&channel.to_string()) {
                Some(decoded) => decoded.clone().map(Some),
                None => unattributed.clone().map_or(Ok(None), Err),
            };
            (*channel, lookup)
        })
        .collect()
}

async fn load_session_with<R>(
    fetch: impl Future<Output = Result<Option<R>, sqlx::Error>>,
    read: impl Fn(&R, &str) -> Result<Option<String>, sqlx::Error>,
) -> Result<Option<ChannelSessionState>, String> {
    let Some(row) = fetch
        .await
        .map_err(|error| format!("query channel session: {error}"))?
    else {
        return Ok(None);
    };
    decode_session(&row, read).map(Some)
}

fn decode_session<R>(
    row: &R,
    read: impl Fn(&R, &str) -> Result<Option<String>, sqlx::Error>,
) -> Result<ChannelSessionState, String> {
    let get = |field| read(row, field).map_err(|error| format!("decode session {field}: {error}"));
    Ok(ChannelSessionState {
        agent_id: get("agent_id")?,
        provider: get("provider")?,
        status: get("status")?,
        active_dispatch_id: get("active_dispatch_id")?,
        thread_channel_id: get("thread_channel_id")?,
    })
}

/// Writes each row's session fields or its `session_lookup_error`; `cause` names why a failed
/// lookup failed when the caller knows it.
async fn enrich_with<F: Future<Output = Result<Option<ChannelSessionState>, String>>>(
    json: &mut serde_json::Value,
    cause: Option<&'static str>,
    mut lookup: impl FnMut(u64) -> F,
) {
    let Some(mailboxes) = json
        .get_mut("mailboxes")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for mailbox in mailboxes {
        let Some(channel_id) = mailbox
            .get("channel_id")
            .and_then(serde_json::Value::as_u64)
        else {
            continue;
        };
        let result = lookup(channel_id).await;
        // Keep legacy fields compatible; this additive field distinguishes failed measurement.
        mailbox["session_lookup_error"] = match &result {
            Ok(_) => serde_json::Value::Null,
            Err(error) => {
                let mut unavailable = serde_json::json!({
                    "safety_gate": "measurement_unavailable",
                    "fix_safety": crate::domain::fix_safety::FixSafety::NotFixable,
                    "message": error,
                });
                if let Some(cause) = cause {
                    unavailable["cause"] = serde_json::json!(cause);
                }
                unavailable
            }
        };
        if let Ok(Some(session)) = result {
            let active_dispatch_present = session
                .active_dispatch_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty());
            mailbox["session_record_present"] = serde_json::json!(true);
            mailbox["session_agent_id"] = serde_json::json!(session.agent_id);
            mailbox["session_provider"] = serde_json::json!(session.provider);
            mailbox["session_status"] = serde_json::json!(session.status);
            mailbox["session_active_dispatch_id"] = serde_json::json!(session.active_dispatch_id);
            mailbox["session_thread_channel_id"] = serde_json::json!(session.thread_channel_id);
            if active_dispatch_present {
                mailbox["active_dispatch_present"] = serde_json::json!(true);
            }
        } else {
            mailbox["session_record_present"] = serde_json::json!(false);
            mailbox["session_status"] = serde_json::Value::Null;
            mailbox["session_active_dispatch_id"] = serde_json::Value::Null;
        }
    }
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

#[cfg(test)]
mod session_state_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn session_lookup_preserves_failures_and_absence_on_health_wire() {
        for case in [
            "query",
            "agent_id",
            "provider",
            "status",
            "active_dispatch_id",
            "thread_channel_id",
            "absent",
            "null",
            "blank",
            "active",
        ] {
            let failed = !matches!(case, "absent" | "null" | "blank" | "active");
            let lookup = load_session_with(
                async {
                    match case {
                        "query" => Err(sqlx::Error::PoolTimedOut),
                        "absent" => Ok(None),
                        _ => Ok(Some(())),
                    }
                },
                |_, field| {
                    if field == case {
                        return Err(sqlx::Error::ColumnDecode {
                            index: field.into(),
                            source: std::io::Error::other("injected decode failure").into(),
                        });
                    }
                    Ok(match (field, case) {
                        ("active_dispatch_id", "active") => Some(" dispatch-1 ".into()),
                        ("active_dispatch_id", "blank") => Some(" \t ".into()),
                        ("status", _) => Some("working".into()),
                        _ => None,
                    })
                },
            )
            .await;
            assert_eq!(lookup.is_err(), failed, "{case}: {lookup:?}");
            if case == "absent" {
                assert!(lookup.as_ref().unwrap().is_none());
            }
            let mut wire =
                json!({"mailboxes": [{"channel_id": 77, "active_dispatch_present": false}]});
            enrich_with(&mut wire, None, |channel| {
                assert_eq!(channel, 77);
                std::future::ready(lookup.clone())
            })
            .await;
            let mailbox = &wire["mailboxes"][0];
            if failed {
                assert_eq!(
                    mailbox["session_lookup_error"]["safety_gate"], "measurement_unavailable",
                    "{case}: {wire}"
                );
                assert_eq!(mailbox["session_lookup_error"]["fix_safety"], "not_fixable");
                assert!(
                    mailbox["session_lookup_error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains(if case == "query" { "query" } else { case })
                );
            } else {
                assert!(mailbox["session_lookup_error"].is_null(), "{case}: {wire}");
                assert_eq!(mailbox["session_record_present"], case != "absent");
                assert_eq!(mailbox["active_dispatch_present"], case == "active");
                if case == "absent" || case == "null" {
                    assert!(mailbox["session_active_dispatch_id"].is_null());
                }
            }
        }
        assert!(super::load_channel_session_state(None, 77).await.is_err());
    }
}

#[cfg(test)]
#[path = "health_diagnostics/request_batch_pg_tests.rs"]
mod request_batch_pg_tests;
#[cfg(test)]
#[path = "health_diagnostics/request_batch_tests.rs"]
mod request_batch_tests;
