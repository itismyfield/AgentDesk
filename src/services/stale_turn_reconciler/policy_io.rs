use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};

use super::{PolicyMaintenanceIo, maintain_policy_sessions};

struct PolicyPg<'a>(&'a PgPool);

pub async fn maintain_policy_sessions_pg(pool: &PgPool) -> Result<(), String> {
    maintain_policy_sessions(&mut PolicyPg(pool)).await
}

async fn delete_kv_pg(pool: &PgPool, key: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM kv_meta WHERE key = $1")
        .bind(key)
        .execute(pool)
        .await
        .map_err(|error| format!("delete postgres kv_meta {key}: {error}"))?;
    Ok(())
}

fn session_fields(row: &PgRow) -> Value {
    let text = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    json!({
        "session_key": text("session_key"),
        "active_dispatch_id": text("active_dispatch_id"),
        "active_turn_nonce": text("active_turn_nonce"),
    })
}

#[async_trait::async_trait]
impl PolicyMaintenanceIo for PolicyPg<'_> {
    async fn observe(&mut self, _key: &str) -> Result<Value, String> {
        Ok(json!({ "state": "unknown", "reason": "no_terminal_host_witness" }))
    }

    async fn delete_counter(&mut self, key: &str) -> Result<(), String> {
        let _ = delete_kv_pg(self.0, key).await;
        Ok(())
    }

    fn log(&mut self, level: &str, message: String) -> Result<(), String> {
        match level {
            "warn" => tracing::warn!(target: "policy", "{message}"),
            _ => tracing::info!(target: "policy", message = %message, "policy log"),
        }
        Ok(())
    }

    async fn repair(&mut self, _key: &str, _request: Value) -> Result<Value, String> {
        Ok(json!({ "ok": true, "repaired": false, "deferred": "no_terminal_host_witness" }))
    }

    async fn clear_fresh(&mut self, minutes: i32) -> Result<(), String> {
        sqlx::query(
            "DELETE FROM kv_meta
         WHERE key IN (
            SELECT 'deadlock_check:' || session_key
            FROM sessions
            WHERE status IN ('turn_active', 'working')
              AND last_heartbeat >= NOW() - ($1::int * INTERVAL '1 minute')
         )",
        )
        .bind(minutes)
        .execute(self.0)
        .await
        .map_err(|error| format!("clear fresh-session deadlock counters: {error}"))?;
        Ok(())
    }

    async fn working(&mut self, minutes: i32) -> Result<Vec<Value>, String> {
        let rows = sqlx::query(
            "SELECT s.session_key,
                s.active_dispatch_id,
                s.active_turn_nonce
         FROM sessions s
         WHERE s.status IN ('turn_active', 'working')
           AND s.last_heartbeat < NOW() - ($1::int * INTERVAL '1 minute')
         ORDER BY s.last_heartbeat ASC",
        )
        .bind(minutes)
        .fetch_all(self.0)
        .await
        .map_err(|error| format!("list stale working sessions: {error}"))?;

        let sessions = rows.iter().map(session_fields).collect();
        Ok(sessions)
    }

    async fn deadlocks(&mut self, minutes: i32, limit: i32) -> Result<Vec<Value>, String> {
        let rows = sqlx::query(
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
        .fetch_all(self.0)
        .await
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
        sqlx::query(
            "DELETE FROM kv_meta
         WHERE key LIKE 'deadlock_check:%'
           AND REPLACE(key, 'deadlock_check:', '') NOT IN (
              SELECT session_key
              FROM sessions
              WHERE status IN ('turn_active', 'working')
           )",
        )
        .execute(self.0)
        .await
        .map_err(|error| format!("cleanup inactive deadlock counters: {error}"))?;
        Ok(())
    }

    async fn cleanup_history(&mut self, cutoff_ms: i64) -> Result<(), String> {
        sqlx::query(
            "DELETE FROM kv_meta
         WHERE key LIKE 'deadlock_history:%'
           AND regexp_replace(key, '^.*:', '') ~ '^[0-9]+$'
           AND regexp_replace(key, '^.*:', '')::bigint < $1",
        )
        .bind(cutoff_ms)
        .execute(self.0)
        .await
        .map_err(|error| format!("cleanup deadlock history before {cutoff_ms}: {error}"))?;
        Ok(())
    }
}
