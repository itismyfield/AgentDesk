use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::dispatched_sessions::RetryDispatchMeta;
use crate::services::auto_queue::transactions::create_retry_dispatch_pg;
use crate::test_support::wait::poll_within;
use sqlx::PgPool;

async fn setup() -> (TestPostgresDb, PgPool) {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate_with_max_connections(12).await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('retry-agent', 'Retry Agent', 'codex', 'retry-channel')
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&pool)
    .await
    .expect("seed retry agent");
    (database, pool)
}

async fn finish(database: TestPostgresDb, pool: PgPool) {
    pool.close().await;
    database.drop().await;
}

async fn seed_origin(pool: &PgPool, suffix: &str) -> (String, String) {
    let card_id = format!("retry-card-{suffix}");
    let dispatch_id = format!("retry-origin-{suffix}");
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id)
         VALUES ($1, $1, 'in_progress', 'retry-agent')",
    )
    .bind(&card_id)
    .execute(pool)
    .await
    .expect("seed retry card");
    sqlx::query(
        "INSERT INTO task_dispatches
            (id, kanban_card_id, to_agent_id, dispatch_type, status, title, context, retry_count)
         VALUES ($1, $2, 'retry-agent', 'implementation', 'dispatched', $1, '{}', 2)",
    )
    .bind(&dispatch_id)
    .bind(&card_id)
    .execute(pool)
    .await
    .expect("seed origin dispatch");
    (card_id, dispatch_id)
}

async fn seed_owner(
    pool: &PgPool,
    suffix: &str,
    card_id: &str,
    dispatch_id: &str,
    run_status: &str,
    entry_status: &str,
    current_link: bool,
) -> (String, String) {
    let run_id = format!("retry-run-{suffix}");
    let entry_id = format!("retry-entry-{suffix}");
    sqlx::query(
        "INSERT INTO auto_queue_runs (id, repo, agent_id, status)
         VALUES ($1, 'repo', 'retry-agent', $2)",
    )
    .bind(&run_id)
    .bind(run_status)
    .execute(pool)
    .await
    .expect("seed retry run");
    sqlx::query(
        "INSERT INTO auto_queue_entries
            (id, run_id, kanban_card_id, agent_id, status, dispatch_id, retry_count, slot_index)
         VALUES ($1, $2, $3, 'retry-agent', $4, $5, 4, 3)",
    )
    .bind(&entry_id)
    .bind(&run_id)
    .bind(card_id)
    .bind(entry_status)
    .bind(current_link.then_some(dispatch_id))
    .execute(pool)
    .await
    .expect("seed retry entry");
    sqlx::query(
        "INSERT INTO auto_queue_entry_dispatch_history (entry_id, dispatch_id, trigger_source)
         VALUES ($1, $2, 'retry_test')",
    )
    .bind(&entry_id)
    .bind(dispatch_id)
    .execute(pool)
    .await
    .expect("seed retry history");
    sqlx::query(
        "INSERT INTO auto_queue_slots
            (agent_id, slot_index, assigned_run_id, assigned_thread_group)
         VALUES ('retry-agent', 3, $1, 0)
         ON CONFLICT (agent_id, slot_index) DO UPDATE
             SET assigned_run_id = EXCLUDED.assigned_run_id",
    )
    .bind(&run_id)
    .execute(pool)
    .await
    .expect("seed retry slot");
    (run_id, entry_id)
}

fn retry_meta(card_id: String, origin_dispatch_id: String) -> RetryDispatchMeta {
    RetryDispatchMeta {
        origin_dispatch_id,
        card_id,
        to_agent_id: Some("retry-agent".to_string()),
        dispatch_type: Some("implementation".to_string()),
        title: Some("replacement".to_string()),
        context: Some("{}".to_string()),
        retry_count: 2,
    }
}

async fn dispatch_status(pool: &PgPool, dispatch_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM task_dispatches WHERE id = $1")
        .bind(dispatch_id)
        .fetch_one(pool)
        .await
        .expect("load dispatch status")
}

async fn entry_state(pool: &PgPool, entry_id: &str) -> (String, Option<String>, i64, Option<i64>) {
    let row = sqlx::query(
        "SELECT status, dispatch_id, retry_count::BIGINT AS retry_count,
                slot_index::BIGINT AS slot_index
         FROM auto_queue_entries WHERE id = $1",
    )
    .bind(entry_id)
    .fetch_one(pool)
    .await
    .expect("load entry state");
    (
        row.get("status"),
        row.get("dispatch_id"),
        row.get("retry_count"),
        row.get("slot_index"),
    )
}

#[tokio::test]
async fn owner_status_matrix_preserves_retry_budget_and_slot_pg() {
    let (database, pool) = setup().await;
    for status in ["dispatched", "pending", "skipped"] {
        let suffix = format!("matrix-{status}");
        let (card_id, origin_id) = seed_origin(&pool, &suffix).await;
        let (run_id, entry_id) =
            seed_owner(&pool, &suffix, &card_id, &origin_id, "active", status, true).await;
        let replacement =
            create_retry_dispatch_pg(&pool, &retry_meta(card_id.clone(), origin_id.clone()))
                .await
                .expect("create owned retry");
        assert_eq!(dispatch_status(&pool, &origin_id).await, "failed");
        assert_eq!(
            entry_state(&pool, &entry_id).await,
            ("dispatched".to_string(), Some(replacement), 4, Some(3))
        );
        let run_status: String =
            sqlx::query_scalar("SELECT status FROM auto_queue_runs WHERE id = $1")
                .bind(run_id)
                .fetch_one(&pool)
                .await
                .expect("load live run");
        assert_eq!(run_status, "active");
    }
    finish(database, pool).await;
}

#[tokio::test]
async fn concurrent_retries_for_one_origin_create_exactly_one_replacement_pg() {
    let (database, pool) = setup().await;
    let (card_id, origin_id) = seed_origin(&pool, "concurrent").await;
    let mut origin_blocker = pool.begin().await.expect("begin concurrent origin blocker");
    sqlx::query("SELECT id FROM task_dispatches WHERE id = $1 FOR NO KEY UPDATE")
        .bind(&origin_id)
        .fetch_one(&mut *origin_blocker)
        .await
        .expect("lock concurrent origin dispatch");
    let left = tokio::spawn({
        let pool = pool.clone();
        let meta = retry_meta(card_id.clone(), origin_id.clone());
        async move { create_retry_dispatch_pg(&pool, &meta).await }
    });
    poll_within(
        async || retry_origin_waiter_sample(&pool).await,
        std::time::Duration::from_secs(2),
        "PostgreSQL lock waiter",
    )
    .await
    .unwrap();
    let right = tokio::spawn({
        let pool = pool.clone();
        let meta = retry_meta(card_id.clone(), origin_id.clone());
        async move { create_retry_dispatch_pg(&pool, &meta).await }
    });
    poll_within(
        async || {
            let pool = &pool;
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (
             SELECT 1
             FROM pg_stat_activity a
             JOIN pg_locks l ON l.pid = a.pid
             WHERE a.datname = current_database()
               AND a.pid <> pg_backend_pid()
               AND a.wait_event_type = 'Lock'
               AND a.query LIKE 'SELECT pg_advisory_xact_lock%aq_retry%'
               AND l.locktype = 'advisory'
               AND NOT l.granted
         )",
            )
            .fetch_one(pool)
            .await
            .expect("inspect contended retry token");
            if blocked {
                Ok(())
            } else {
                Err("second retry did not contend on the origin retry token".into())
            }
        },
        std::time::Duration::from_secs(2),
        "PostgreSQL lock waiter",
    )
    .await
    .unwrap();
    origin_blocker
        .commit()
        .await
        .expect("release concurrent origin dispatch");
    let results = [
        left.await.expect("left retry"),
        right.await.expect("right retry"),
    ];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let replacements: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM task_dispatches
         WHERE kanban_card_id = $1 AND id <> $2",
    )
    .bind(card_id)
    .bind(origin_id)
    .fetch_one(&pool)
    .await
    .expect("count replacements");
    assert_eq!(replacements, 1);
    finish(database, pool).await;
}

async fn retry_origin_waiter_sample(pool: &PgPool) -> Result<(), String> {
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM pg_stat_activity
             WHERE datname = current_database()
               AND pid <> pg_backend_pid()
               AND wait_event_type = 'Lock'
               AND query LIKE 'UPDATE task_dispatches%'
         )",
    )
    .fetch_one(pool)
    .await
    .expect("inspect blocked retry");
    if blocked {
        Ok(())
    } else {
        Err("retry did not block on the origin dispatch row".into())
    }
}
