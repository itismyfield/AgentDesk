use std::collections::HashMap;

use sqlx::Row;

use super::{ChannelSessionState, session_state};
use crate::services::hang_forensics::ProbedPool;

pub(crate) const HEALTH_KV_QUERY: &str = "SELECT key, value FROM kv_meta WHERE key = ANY($1)";

/// The latest row per channel, in the single-channel lookup's order.
pub(crate) const MAILBOX_SESSIONS_QUERY: &str = "SELECT DISTINCT ON (thread_channel_id)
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

/// `None` when the read failed, so an unknown override is not mistaken for an absent one.
pub(super) async fn load_health_kv_meta(probed: ProbedPool<'_>) -> Option<HealthKvMeta> {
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

pub(super) async fn load_channel_session_states(
    probed: ProbedPool<'_>,
    channels: &[u64],
) -> SessionLookups {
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

/// A query error fails every channel; a row that fails to decode fails only its channel, or
/// every channel without a decoded row when its channel column itself is unreadable.
pub(super) fn map_session_rows<R>(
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
                found.insert(key, session_state::decode(row, &read));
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

#[cfg(test)]
#[path = "request_batch_pg_tests.rs"]
mod pg_tests;
#[cfg(test)]
#[path = "request_batch_tests.rs"]
mod tests;
