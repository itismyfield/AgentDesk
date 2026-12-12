//! The activate tail and the empty-run short-circuit must obey the same
//! completion gates as every other derived entry point.

use super::activate_command::finalize_activate_run_and_build_response;
use super::slot_routes::load_run_status_pg;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::error::ErrorCode;
use crate::services::auto_queue::AutoQueueLogContext;
use axum::http::StatusCode;
use sqlx::PgPool;

async fn setup_pool(pg_db: &TestPostgresDb) -> PgPool {
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('agent-1', 'Agent 1', 'claude', '123')",
    )
    .execute(&pool)
    .await
    .expect("seed agent");
    sqlx::query(
        "INSERT INTO auto_queue_runs (id, repo, agent_id, status)
         VALUES ('run-1', 'repo-1', 'agent-1', 'active')",
    )
    .execute(&pool)
    .await
    .expect("seed run");
    sqlx::query(
        "INSERT INTO auto_queue_slots
            (agent_id, slot_index, assigned_run_id, assigned_thread_group, thread_id_map)
         VALUES ('agent-1', 0, 'run-1', 0, CAST('{}' AS jsonb))",
    )
    .execute(&pool)
    .await
    .expect("seed slot");
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id)
         VALUES ('card-1', 'Card 1', 'in_progress', 'agent-1')",
    )
    .execute(&pool)
    .await
    .expect("seed card");
    sqlx::query(
        "INSERT INTO auto_queue_entries (id, run_id, kanban_card_id, agent_id, status)
         VALUES ('entry-1', 'run-1', 'card-1', 'agent-1', 'failed')",
    )
    .execute(&pool)
    .await
    .expect("seed entry");
    pool
}

#[tokio::test]
async fn run_status_preserves_auto_queue_http_errors_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = setup_pool(&pg_db).await;
    assert_eq!(load_run_status_pg(&pool, "run-1").await.unwrap(), "active");

    let missing = load_run_status_pg(&pool, "missing").await.unwrap_err();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(missing.code(), ErrorCode::AutoQueue);
    assert_eq!(missing.message(), "auto-queue run 'missing' not found");

    pool.close().await;
    let closed = load_run_status_pg(&pool, "run-1").await.unwrap_err();
    assert_eq!(closed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(closed.code(), ErrorCode::AutoQueue);
    assert!(
        closed
            .message()
            .starts_with("load auto-queue run 'run-1': ")
    );
    pg_db.drop().await;
}

async fn run_status(pool: &PgPool, run_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM auto_queue_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("run status")
}

async fn slot_run(pool: &PgPool) -> Option<String> {
    sqlx::query_scalar(
        "SELECT assigned_run_id FROM auto_queue_slots WHERE agent_id = 'agent-1' AND slot_index = 0",
    )
    .fetch_one(pool)
    .await
    .expect("slot assignment")
}

async fn outbox_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::BIGINT FROM message_outbox")
        .fetch_one(pool)
        .await
        .expect("outbox count")
}

/// Contract: a drained activate defers while the phase-gate grace window is
/// open and, once it closes, completes with exactly one notification.
#[tokio::test]
async fn activate_tail_obeys_grace_window_and_notifies_once_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = setup_pool(&pg_db).await;
    let ctx = AutoQueueLogContext::new().run("run-1");
    sqlx::query(
        "UPDATE auto_queue_runs SET phase_gate_grace_until = NOW() + INTERVAL '30 seconds'
         WHERE id = 'run-1'",
    )
    .execute(&pool)
    .await
    .expect("open grace window");

    let (status, _) =
        finalize_activate_run_and_build_response(&pool, "run-1", &ctx, vec![], vec![])
            .await
            .expect("activate response during grace");
    assert_eq!(status, StatusCode::OK);
    assert_eq!(run_status(&pool, "run-1").await, "active");
    assert_eq!(slot_run(&pool).await.as_deref(), Some("run-1"));
    assert_eq!(outbox_count(&pool).await, 0);

    sqlx::query("UPDATE auto_queue_runs SET phase_gate_grace_until = NULL WHERE id = 'run-1'")
        .execute(&pool)
        .await
        .expect("close grace window");
    for _ in 0..2 {
        let (status, _) =
            finalize_activate_run_and_build_response(&pool, "run-1", &ctx, vec![], vec![])
                .await
                .expect("activate response after grace");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(run_status(&pool, "run-1").await, "completed");
        assert_eq!(slot_run(&pool).await, None);
        assert_eq!(outbox_count(&pool).await, 1);
    }

    pool.close().await;
    pg_db.drop().await;
}
