use chrono::{DateTime, Utc};
use sqlx::{PgExecutor, PgPool};

pub(crate) async fn shared_config_initialized(pool: &PgPool) -> Result<bool, String> {
    sqlx::query_scalar(
        "SELECT count(*) = 2 FROM kv_meta WHERE key IN ('server_port', 'runtime-config')",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| format!("check hub-owned shared configuration: {error}"))
}

pub async fn put_kv_meta(db: impl PgExecutor<'_>, key: &str, value: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await
    .map(drop)
}

pub(crate) async fn upsert_kv_meta(pool: &PgPool, key: &str, value: &str) -> Result<(), String> {
    put_kv_meta(pool, key, value)
        .await
        .map_err(|error| format!("upsert kv_meta {key}: {error}"))
}

pub async fn put_permanent_kv_meta(
    db: impl PgExecutor<'_>,
    key: &str,
    value: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value, expires_at)
         VALUES ($1, $2, NULL)
         ON CONFLICT (key) DO UPDATE
         SET value = EXCLUDED.value,
             expires_at = EXCLUDED.expires_at",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await
    .map(drop)
}

pub async fn put_kv_meta_if_absent(pool: &PgPool, key: &str, value: &str) -> sqlx::Result<bool> {
    sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2) ON CONFLICT (key) DO NOTHING")
        .bind(key)
        .bind(value)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
}

pub async fn compare_exchange_kv_meta(
    pool: &PgPool,
    key: &str,
    expected: &str,
    value: &str,
    notify: Option<&str>,
) -> sqlx::Result<bool> {
    sqlx::query(
        "UPDATE kv_meta SET value=$3 WHERE key=$1 AND value=$2
         RETURNING CASE WHEN $4::text IS NOT NULL THEN pg_notify($4,'')::text END",
    )
    .bind(key)
    .bind(expected)
    .bind(value)
    .bind(notify)
    .fetch_optional(pool)
    .await
    .map(|row| row.is_some())
}

pub async fn claim_handoff(pool: &PgPool, key: &str, raw: &str, local: &str) -> sqlx::Result<bool> {
    sqlx::query("UPDATE kv_meta SET value='unconfirmed' WHERE key=$1 AND value=$2
          AND NOT EXISTS (SELECT FROM intake_session_owners WHERE status='active' AND provider=$2::jsonb->1->>'provider'
          AND raw_channel_id=$2::jsonb->1->>'channel_id' AND owner_instance_id<>$3)")
        .bind(key).bind(raw).bind(local).execute(pool).await
        .map(|result| result.rows_affected() == 1)
}

pub async fn handoff_result(pool: &PgPool, key: &str) -> sqlx::Result<String> {
    sqlx::query_scalar("UPDATE kv_meta SET value=CASE WHEN value IN ('delivered','failed') THEN value ELSE 'unconfirmed' END WHERE key=$1 RETURNING value")
        .bind(key).fetch_one(pool).await
}

pub(crate) async fn seed_decision_notices(pool: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value)
         SELECT 'decision_result_notices_since', COALESCE((
             SELECT MAX(created_at)::text FROM decision_input_events
             WHERE kind='selection' AND created_at <= NOW() - INTERVAL '24 hours'
         ), '-infinity')
         WHERE NOT EXISTS (SELECT 1 FROM kv_meta WHERE key='decision_result_notices_since')
         ON CONFLICT (key) DO NOTHING",
    )
    .execute(pool)
    .await
    .map(drop)
}

pub(crate) async fn mark_retained_inputs(
    db: impl PgExecutor<'_>,
    start: i64,
) -> sqlx::Result<Vec<(i64, String, DateTime<Utc>, Option<String>)>> {
    sqlx::query_as(
        "WITH fresh AS (
            SELECT id, target, created_at, reason_code, 'workspace_ops:retained:' || id::text AS marker
            FROM message_outbox m WHERE source='retained_input_notice' AND created_at >= $1
            AND NOT EXISTS (SELECT 1 FROM kv_meta WHERE key='workspace_ops:retained:' || m.id::text)
         ), recorded AS (
            INSERT INTO kv_meta(key,value) SELECT marker,'1' FROM fresh
            ON CONFLICT(key) DO NOTHING RETURNING key
         ) SELECT id,target,created_at,reason_code FROM fresh JOIN recorded ON marker=key ORDER BY id",
    )
    .bind(DateTime::from_timestamp_micros(start))
    .fetch_all(db)
    .await
}

pub async fn replace_kv_meta(
    db: impl PgExecutor<'_>,
    keys: Vec<&str>,
    values: Vec<Option<String>>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH desired AS (SELECT * FROM UNNEST($1::text[], $2::text[]) AS d(key, value)),
              cleared AS (DELETE FROM kv_meta USING desired
                          WHERE kv_meta.key = desired.key AND desired.value IS NULL)
         INSERT INTO kv_meta (key, value)
         SELECT key, value FROM desired WHERE value IS NOT NULL
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = NULL",
    )
    .bind(keys)
    .bind(values)
    .execute(db)
    .await
    .map(drop)
}

pub async fn record_maintenance_kv_meta(
    pool: &PgPool,
    keys: Vec<&str>,
    values: Vec<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value)
         SELECT * FROM UNNEST($1::text[], $2::text[])
         ON CONFLICT (key) DO UPDATE SET value = CASE
             WHEN EXCLUDED.key ~ ':(run|failure)_count$' THEN
                 CASE WHEN substring(kv_meta.value FROM '^[+-]?[0-9]{1,19}$')::numeric
                           BETWEEN -9223372036854775808 AND 9223372036854775807
                      THEN LEAST(kv_meta.value::numeric + 1, 9223372036854775807)::text
                      ELSE '1' END
             ELSE EXCLUDED.value END",
    )
    .bind(keys)
    .bind(values)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn advance_kv_meta_time(
    db: impl PgExecutor<'_>,
    key: &str,
    value: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value
         WHERE kv_meta.value::TIMESTAMPTZ < EXCLUDED.value::TIMESTAMPTZ",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await
    .map(|result| result.rows_affected() > 0)
}

pub async fn put_or_merge_kv_meta(
    db: impl PgExecutor<'_>,
    key: &str,
    initial: Option<&str>,
    fields: serde_json::Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, COALESCE($2, $3::jsonb::text))
         ON CONFLICT (key) DO UPDATE SET value = (kv_meta.value::jsonb || $3::jsonb)::text",
    )
    .bind(key)
    .bind(initial)
    .bind(fields)
    .execute(db)
    .await
    .map(drop)
}

pub async fn merge_kv_meta(
    pool: &PgPool,
    key: &str,
    fields: serde_json::Value,
) -> Result<bool, sqlx::Error> {
    sqlx::query("UPDATE kv_meta SET value = (value::jsonb || $2::jsonb)::text WHERE key = $1")
        .bind(key)
        .bind(fields)
        .execute(pool)
        .await
        .map(|updated| updated.rows_affected() == 1)
}

pub async fn merge_absent_kv_meta_field(
    pool: &PgPool,
    key: &str,
    field: &str,
    text: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE kv_meta SET value = (value::jsonb || jsonb_build_object($2::text, $3::text))::text
          WHERE key = $1 AND NOT (value::jsonb ? $2::text)",
    )
    .bind(key)
    .bind(field)
    .bind(text)
    .execute(pool)
    .await
    .map(drop)
}

pub async fn bind_delegation_route(
    db: impl PgExecutor<'_>,
    reference: &str,
    route: serde_json::Value,
) -> Result<Option<serde_json::Value>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2::JSONB::TEXT)
         ON CONFLICT (key) DO UPDATE SET value = kv_meta.value
          WHERE kv_meta.value::JSONB->>'origin_id' = $2::JSONB->>'origin_id'
            AND kv_meta.value::JSONB->>'requester_agent' = $2::JSONB->>'requester_agent'
            AND kv_meta.value::JSONB->>'worker_agent' = $2::JSONB->>'worker_agent'
         RETURNING value::JSONB",
    )
    .bind(reference)
    .bind(route)
    .fetch_optional(db)
    .await
}

pub async fn delete_kv_meta(db: impl PgExecutor<'_>, keys: &[&str]) -> Result<(), String> {
    sqlx::query("DELETE FROM kv_meta WHERE key = ANY($1)")
        .bind(keys)
        .execute(db)
        .await
        .map_err(|error| format!("delete kv_meta {keys:?}: {error}"))?;
    Ok(())
}

pub async fn delete_kv_meta_value(pool: &PgPool, key: &str, value: &str) -> sqlx::Result<bool> {
    sqlx::query("DELETE FROM kv_meta WHERE key = $1 AND value = $2")
        .bind(key)
        .bind(value)
        .execute(pool)
        .await
        .map(|result| result.rows_affected() == 1)
}

pub(crate) async fn delete_kv_meta_prefix(pool: &PgPool, prefix: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM kv_meta WHERE starts_with(key, $1)")
        .bind(prefix)
        .execute(pool)
        .await
        .map_err(|error| format!("delete retired kv_meta prefix {prefix}: {error}"))?;
    Ok(())
}

pub(crate) async fn delete_waiting_rotations(
    db: impl PgExecutor<'_>,
    prefix: &str,
    max_attempts: i32,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM kv_meta
         WHERE CASE WHEN starts_with(key, $1)
                    THEN (value::jsonb->>'attempts')::int < $2 ELSE FALSE END",
    )
    .bind(prefix)
    .bind(max_attempts)
    .execute(db)
    .await
    .map(drop)
}

pub async fn delete_fresh_deadlock_checks(pool: &PgPool, minutes: i32) -> Result<(), sqlx::Error> {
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
    .execute(pool)
    .await
    .map(drop)
}

pub async fn delete_inactive_deadlock_checks(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM kv_meta
         WHERE key LIKE 'deadlock_check:%'
           AND REPLACE(key, 'deadlock_check:', '') NOT IN (
              SELECT session_key
              FROM sessions
              WHERE status IN ('turn_active', 'working')
           )",
    )
    .execute(pool)
    .await
    .map(drop)
}

pub async fn delete_deadlock_history_before(
    pool: &PgPool,
    cutoff_ms: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM kv_meta
         WHERE key LIKE 'deadlock_history:%'
           AND regexp_replace(key, '^.*:', '') ~ '^[0-9]+$'
           AND regexp_replace(key, '^.*:', '')::bigint < $1",
    )
    .bind(cutoff_ms)
    .execute(pool)
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, services::settings::startup::startup_reseed};

    #[tokio::test]
    async fn startup_reseed_removes_retired_keys_and_literal_prefixes_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let retired = [
            "merge_automation_enabled",
            "merge_strategy",
            "merge_strategy_mode",
            "merge_allowed_authors",
            "maxReviewRounds",
            "maxChainDepth",
            "inProgressStaleMin",
            "requestedAckTimeoutMin",
            "long_turn_alert_interval_min",
            "health_port",
            "test_tier_write",
            "kanban_manager_channel_id",
            "merge_strategy_mode:card:one",
            "merge_strategy_mode:card:two",
            "merge_strategy_mode:card:",
            "escalation_thread:one",
            "escalation_thread:two",
            "escalation_thread:",
        ];
        let retained = [
            "max_review_rounds",
            "merge_strategy_mode:cards:keep",
            "merge_strategy_mode:card",
            "merge_strategy_mode_extra",
            "escalation_other:keep",
            "escalation_thread",
            "mergeXstrategyXmode:card:keep",
            "escalationXthread:keep",
        ];
        for key in retired.iter().chain(&retained) {
            upsert_kv_meta(&pool, key, "7").await.unwrap();
        }
        let config = Config::default();
        for _ in 0..2 {
            startup_reseed(&pool, &config).await.unwrap();
            for key in retired {
                let value: Option<String> =
                    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
                        .bind(key)
                        .fetch_optional(&pool)
                        .await
                        .unwrap();
                assert_eq!(value, None, "retired key {key} must be deleted at boot");
            }
            for key in retained {
                let value: String = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(key)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                assert_eq!(value, "7", "adjacent/live key {key} must survive boot");
            }
        }
        pool.close().await;
        db.drop().await;
    }
}
