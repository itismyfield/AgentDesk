use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};

use super::policy_maintenance::MaintenanceDeadline;
use super::{PolicyMaintenanceIo, host_repair, maintain_policy_sessions};

pub(super) struct PolicyPg<'a> {
    pool: &'a PgPool,
    deadline: MaintenanceDeadline,
}

impl<'a> PolicyPg<'a> {
    pub(super) fn new(pool: &'a PgPool) -> Self {
        Self {
            pool,
            deadline: MaintenanceDeadline::current(),
        }
    }
}

pub async fn maintain_policy_sessions_pg(pool: &PgPool) -> Result<(), String> {
    maintain_policy_sessions(&mut PolicyPg::new(pool)).await
}

pub(crate) fn list_inflights() -> Vec<Value> {
    let mut results = Vec::new();
    let Some(root) = crate::config::runtime_root() else {
        return results;
    };
    let inflight_dir = root.join("runtime/discord_inflight");
    for provider in crate::services::provider::supported_provider_ids() {
        let Ok(entries) = std::fs::read_dir(inflight_dir.join(provider)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "json")
                && let Ok(content) = std::fs::read_to_string(&path)
                && let Ok(data) = serde_json::from_str::<Value>(&content)
            {
                let text = |key: &str| data[key].as_str().unwrap_or("");
                let field = |key: &str, default| data.get(key).cloned().unwrap_or(default);
                results.push(json!({
                    "channel_id": path.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
                    "provider": provider,
                    "started_at": text("started_at"),
                    "updated_at": text("updated_at"),
                    "channel_name": text("channel_name"),
                    "tmux_session_name": text("tmux_session_name"),
                    "session_id": data["session_id"],
                    "request_owner_user_id": field("request_owner_user_id", json!(0)),
                    "user_msg_id": field("user_msg_id", json!(0)),
                    "any_tool_used": field("any_tool_used", json!(false)),
                    "has_post_tool_text": field("has_post_tool_text", json!(false)),
                    "rebind_origin": field("rebind_origin", json!(false)),
                    "turn_source": data["turn_source"],
                    "session_key": text("session_key"),
                    "dispatch_id": text("dispatch_id"),
                }));
            }
        }
    }
    results
}

fn session_fields(row: &PgRow) -> Value {
    let text = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    json!({
        "session_key": text("session_key"),
        "active_dispatch_id": text("active_dispatch_id"),
        "active_turn_nonce": text("active_turn_nonce"),
    })
}

impl PolicyMaintenanceIo for PolicyPg<'_> {
    async fn observe(&mut self, key: &str) -> Result<Value, String> {
        host_repair::observe_session_host(self.pool, key, self.deadline).await
    }

    fn inflights(&mut self) -> Result<Vec<Value>, String> {
        Ok(list_inflights())
    }

    async fn delete_counter(&mut self, key: &str) -> Result<(), String> {
        let delete = sqlx::query("DELETE FROM kv_meta WHERE key = $1")
            .bind(key)
            .execute(self.pool);
        let _ = self.deadline.run(delete).await;
        Ok(())
    }

    fn log(&mut self, level: &str, message: String) -> Result<(), String> {
        match level {
            "warn" => tracing::warn!(target: "policy", "{message}"),
            _ => tracing::info!(target: "policy", message = %message, "policy log"),
        }
        Ok(())
    }

    async fn repair(&mut self, key: &str, request: Value) -> Result<Value, String> {
        let key = host_repair::valid_session_key(key)?;
        let request = serde_json::from_value(request)
            .map_err(|error| format!("invalid repair request: {error}"))?;
        self.deadline
            .run(host_repair::repair_stale_session_pg(
                self.pool, &key, request,
            ))
            .await?
    }

    async fn clear_fresh(&mut self, minutes: i32) -> Result<(), String> {
        let delete = sqlx::query(
            "DELETE FROM kv_meta
                 WHERE key IN (
                    SELECT 'deadlock_check:' || session_key
                    FROM sessions
                    WHERE status IN ('turn_active', 'working')
                      AND last_heartbeat >= NOW() - ($1::int * INTERVAL '1 minute')
                 )",
        )
        .bind(minutes)
        .execute(self.pool);
        self.deadline
            .run(delete)
            .await?
            .map_err(|error| format!("clear fresh-session deadlock counters: {error}"))?;
        Ok(())
    }

    async fn working(&mut self, minutes: i32) -> Result<Vec<Value>, String> {
        let select = sqlx::query(
            "SELECT s.session_key,
                        s.active_dispatch_id,
                        s.active_turn_nonce
                 FROM sessions s
                 WHERE s.status IN ('turn_active', 'working')
                   AND s.last_heartbeat < NOW() - ($1::int * INTERVAL '1 minute')
                 ORDER BY s.last_heartbeat ASC",
        )
        .bind(minutes)
        .fetch_all(self.pool);
        let rows = self
            .deadline
            .run(select)
            .await?
            .map_err(|error| format!("list stale working sessions: {error}"))?;
        Ok(rows.iter().map(session_fields).collect())
    }

    async fn deadlocks(&mut self, minutes: i32, limit: i32) -> Result<Vec<Value>, String> {
        let select = sqlx::query(
            "SELECT session_key,
                        agent_id,
                        active_dispatch_id,
                        active_turn_nonce,
                        last_heartbeat
                 FROM sessions
                 WHERE status IN ('turn_active', 'working')
                   AND session_key NOT LIKE '%deadlock-manager%'
                   AND last_heartbeat < NOW() - ($1::int * INTERVAL '1 minute')
                 ORDER BY last_heartbeat ASC
                 LIMIT $2",
        )
        .bind(minutes)
        .bind(limit)
        .fetch_all(self.pool);
        let rows = self
            .deadline
            .run(select)
            .await?
            .map_err(|error| format!("list deadlock candidates: {error}"))?;
        let sessions = rows
            .iter()
            .map(|row| {
                let mut session = session_fields(row);
                session["agent_id"] =
                    json!(row.try_get::<Option<String>, _>("agent_id").ok().flatten());
                let last_heartbeat = row
                    .try_get::<Option<DateTime<Utc>>, _>("last_heartbeat")
                    .ok()
                    .flatten();
                session["last_heartbeat"] =
                    json!(last_heartbeat.map(|ts| ts.format("%Y-%m-%d %H:%M:%S").to_string()));
                session
            })
            .collect();
        Ok(sessions)
    }

    async fn cleanup_inactive(&mut self) -> Result<(), String> {
        let delete = sqlx::query(
            "DELETE FROM kv_meta
                 WHERE key LIKE 'deadlock_check:%'
                   AND REPLACE(key, 'deadlock_check:', '') NOT IN (
                      SELECT session_key
                      FROM sessions
                      WHERE status IN ('turn_active', 'working')
                   )",
        )
        .execute(self.pool);
        self.deadline
            .run(delete)
            .await?
            .map_err(|error| format!("cleanup inactive deadlock counters: {error}"))?;
        Ok(())
    }

    async fn cleanup_history(&mut self, cutoff_ms: i64) -> Result<(), String> {
        let delete = sqlx::query(
            "DELETE FROM kv_meta
                 WHERE key LIKE 'deadlock_history:%'
                   AND regexp_replace(key, '^.*:', '') ~ '^[0-9]+$'
                   AND regexp_replace(key, '^.*:', '')::bigint < $1",
        )
        .bind(cutoff_ms)
        .execute(self.pool);
        self.deadline
            .run(delete)
            .await?
            .map_err(|error| format!("cleanup deadlock history before {cutoff_ms}: {error}"))?;
        Ok(())
    }
}
