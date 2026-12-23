use super::gc_stale_thread_sessions_with_probe_pg;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::test_support::{TOKEN, owner, record, wire};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::session_host::SessionPresence;
use serde_json::Value;
use sqlx::PgPool;
use std::sync::{Arc, Mutex};

async fn seed_row(pool: &PgPool, key: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO sessions (
             session_key, provider, identity_kind, discord_token_hash, channel_id,
             status, thread_channel_id, last_heartbeat,
             hosted_execution
         ) VALUES ($1, 'claude', 'discord_channel', $2, $1,
                   'idle', '1500651310345000000', NOW() - INTERVAL '2 hours',
                   $3) RETURNING id",
    )
    .bind(key)
    .bind(TOKEN)
    .bind(wire(&record(&owner(key), "retired", HostedState::Retired)))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn row_snapshot(pool: &PgPool, id: i64) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn assert_deleted(pool: &PgPool, key: &str) {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE session_key = $1)")
            .bind(key)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!exists, "positive deletion control survived: {key}");
}

#[tokio::test]
async fn thread_gc_rechecks_turn_occupancy_and_deadline_after_missing_probe_pg() {
    let root_guard = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for change in [
        "turn-active",
        "awaiting-user",
        "awaiting-bg",
        "dispatch",
        "children",
        "open-child",
        "heartbeat",
        "thread-null",
    ] {
        let key = format!("test-host:AgentDesk-claude-gc-turn-{change}");
        let control = format!("test-host:AgentDesk-claude-gc-control-{change}");
        let id = seed_row(&pool, &key).await;
        seed_row(&pool, &control).await;
        let changed = Arc::new(Mutex::new(None));
        let deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |probe_key| {
            let (pool, key, changed) = (pool.clone(), key.clone(), changed.clone());
            async move {
                if probe_key == key {
                    if change == "open-child" {
                        sqlx::query(
                            "INSERT INTO sessions (
                                 session_key, provider, status, parent_session_id
                             ) VALUES ($1, 'claude', 'turn_active', $2)",
                        )
                        .bind(format!("{key}-child"))
                        .bind(id)
                        .execute(&pool)
                        .await
                        .unwrap();
                    } else {
                        let sql = match change {
                            "turn-active" => {
                                "UPDATE sessions SET status = 'turn_active' WHERE id = $1"
                            }
                            "awaiting-user" => {
                                "UPDATE sessions SET status = 'awaiting_user' WHERE id = $1"
                            }
                            "awaiting-bg" => {
                                "UPDATE sessions SET status = 'awaiting_bg' WHERE id = $1"
                            }
                            "dispatch" => {
                                "UPDATE sessions SET active_dispatch_id = 'new-turn' WHERE id = $1"
                            }
                            "children" => "UPDATE sessions SET active_children = 1 WHERE id = $1",
                            "heartbeat" => {
                                "UPDATE sessions SET last_heartbeat = NOW() WHERE id = $1"
                            }
                            "thread-null" => {
                                "UPDATE sessions SET thread_channel_id = NULL WHERE id = $1"
                            }
                            _ => unreachable!(),
                        };
                        sqlx::query(sql).bind(id).execute(&pool).await.unwrap();
                    }
                    let snapshot = row_snapshot(&pool, id).await;
                    *changed.lock().unwrap() = Some(snapshot);
                }
                SessionPresence::Missing
            }
        })
        .await;
        assert_eq!(
            deleted.as_slice(),
            std::slice::from_ref(&control),
            "{change}"
        );
        assert_deleted(&pool, &control).await;
        let expected = changed
            .lock()
            .unwrap()
            .take()
            .expect("candidate was probed");
        let kept = row_snapshot(&pool, id).await;
        assert_eq!(kept, expected, "{change}");
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
    db.drop().await;
    drop(root_guard);
}

#[tokio::test]
async fn thread_gc_rechecks_snapshot_identity_after_missing_probe_pg() {
    let root_guard = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for change in ["raw", "provider", "kind", "token", "channel", "key"] {
        let key = format!("test-host:AgentDesk-claude-gc-snapshot-{change}");
        let control = format!("test-host:AgentDesk-claude-gc-snapshot-control-{change}");
        let id = seed_row(&pool, &key).await;
        seed_row(&pool, &control).await;
        let changed = Arc::new(Mutex::new(None));
        let deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |probe_key| {
            let (pool, key, changed) = (pool.clone(), key.clone(), changed.clone());
            async move {
                if probe_key == key {
                    if change == "raw" {
                        let retired = wire(&record(&owner(&key), "new", HostedState::Retired));
                        sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
                            .bind(id)
                            .bind(retired)
                            .execute(&pool)
                            .await
                            .unwrap();
                    } else {
                        let sql = match change {
                            "provider" => "UPDATE sessions SET provider = 'codex' WHERE id = $1",
                            "kind" => {
                                "UPDATE sessions SET identity_kind = 'scheduled_snapshot' WHERE id = $1"
                            }
                            "token" => {
                                "UPDATE sessions SET discord_token_hash = 'discord_other' WHERE id = $1"
                            }
                            "channel" => {
                                "UPDATE sessions SET channel_id = 'new-channel' WHERE id = $1"
                            }
                            "key" => {
                                "UPDATE sessions SET session_key = session_key || '-new' WHERE id = $1"
                            }
                            _ => unreachable!(),
                        };
                        sqlx::query(sql).bind(id).execute(&pool).await.unwrap();
                    }
                    let snapshot = row_snapshot(&pool, id).await;
                    *changed.lock().unwrap() = Some(snapshot);
                }
                SessionPresence::Missing
            }
        })
        .await;
        assert_eq!(
            deleted.as_slice(),
            std::slice::from_ref(&control),
            "{change}"
        );
        assert_deleted(&pool, &control).await;
        let expected = changed
            .lock()
            .unwrap()
            .take()
            .expect("candidate was probed");
        let kept = row_snapshot(&pool, id).await;
        assert_eq!(kept, expected, "{change}");
        sqlx::query("DELETE FROM sessions")
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;
    db.drop().await;
    drop(root_guard);
}

#[tokio::test]
async fn thread_gc_keeps_unknown_host_and_probe_failure_before_delete_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let unbound = "test-host:AgentDesk-claude-unbound";
    let id = seed_row(&pool, unbound).await;
    sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let before = row_snapshot(&pool, id).await;
    let refused = "test-host:AgentDesk-claude-refused";
    let refused_id = seed_row(&pool, refused).await;
    let refused_before = row_snapshot(&pool, refused_id).await;
    let deleted = gc_stale_thread_sessions_with_probe_pg(&pool, |candidate| async move {
        assert_eq!(candidate, refused);
        SessionPresence::ProbeFailed
    })
    .await;
    assert!(deleted.is_empty());
    assert_eq!(row_snapshot(&pool, id).await, before);
    assert_eq!(row_snapshot(&pool, refused_id).await, refused_before);
    pool.close().await;
    db.drop().await;
}
