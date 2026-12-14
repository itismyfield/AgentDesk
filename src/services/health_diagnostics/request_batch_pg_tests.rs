use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use serde_json::json;
/// One key at a time, as each report loader read it.
async fn kv_oracle(pool: &sqlx::PgPool, key: &str) -> Option<serde_json::Value> {
    let raw = sqlx::query_scalar::<_, String>("SELECT value FROM kv_meta WHERE key = $1 LIMIT 1")
        .bind(key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()?;
    serde_json::from_str(&raw).ok()
}

async fn batched(pool: &sqlx::PgPool) -> HealthKvMeta {
    load_health_kv_meta(ProbedPool::wrap(Some(pool)).unwrap())
        .await
        .expect("kv read")
}

async fn assert_same(pool: &sqlx::PgPool, label: &str) {
    let kv = batched(pool).await;
    assert_eq!(
        kv.config_audit,
        kv_oracle(pool, "config_audit_report").await,
        "{label}"
    );
    assert_eq!(
        kv.runtime_config,
        kv_oracle(pool, "runtime-config").await,
        "{label}"
    );
}

async fn exec(pool: &sqlx::PgPool, sql: &'static str) {
    sqlx::query(sql).execute(pool).await.unwrap();
}

#[tokio::test]
async fn health_batch_queries_preserve_main_semantics() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;

    assert_same(&pool, "empty").await;
    exec(
        &pool,
        "INSERT INTO kv_meta (key, value) VALUES
        ('config_audit_report', '{\"checked\":1}'),
        ('runtime-config', NULL),
        ('unrelated', '{}')",
    )
    .await;
    assert_same(&pool, "kv").await;
    let kv = batched(&pool).await;
    assert_eq!(kv.config_audit, Some(json!({"checked": 1})));
    assert_eq!(kv.runtime_config, None);
    exec(&pool, "UPDATE kv_meta SET value = '{\"dispatchRateLimitGateDangerPct\":77}' WHERE key = 'runtime-config'").await;
    assert_same(&pool, "runtime config").await;
    assert_eq!(batched(&pool).await.dispatch_gate_overrides().1, Some(77));

    // Latest heartbeat wins, a NULL heartbeat sorts last, and a heartbeat tie goes to the higher id.
    exec(&pool, "INSERT INTO sessions (session_key, provider, status, active_dispatch_id, thread_channel_id, last_heartbeat) VALUES
        ('a-old', 'claude', 'idle', NULL, '101', NOW() - INTERVAL '1 hour'),
        ('a-new', 'claude', 'turn_active', 'd-1', '101', NOW()),
        ('a-null', 'codex', 'turn_active', NULL, '101', NULL),
        ('b-null', 'codex', 'idle', NULL, '102', NULL),
        ('c-tie-1', 'claude', 'idle', NULL, '103', '2026-10-01T00:00:00Z'),
        ('c-tie-2', 'codex', 'awaiting_user', ' ', '103', '2026-10-01T00:00:00Z')").await;
    let channels = [101, 102, 103, 104, 101];
    let bulk = load_channel_session_states(ProbedPool::wrap(Some(&pool)).unwrap(), &channels).await;
    assert_eq!(bulk.len(), 4);
    for channel in channels {
        let oracle = super::super::load_channel_session_state(Some(&pool), channel).await;
        assert_eq!(
            serde_json::to_value(&bulk[&channel]).unwrap(),
            serde_json::to_value(&oracle).unwrap(),
            "channel {channel}"
        );
    }
    let status = |channel| {
        bulk[&channel]
            .as_ref()
            .unwrap()
            .as_ref()
            .map(|s| s.status.clone())
    };
    assert_eq!(
        [status(101), status(102), status(103), status(104)],
        [
            Some(Some("turn_active".into())),
            Some(Some("idle".into())),
            Some(Some("awaiting_user".into())),
            None
        ]
    );

    pool.close().await;
    db.drop().await;
}
