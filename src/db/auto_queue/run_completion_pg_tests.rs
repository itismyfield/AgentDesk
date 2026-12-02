//! Acceptance tests for the single derived run-completion writer: readiness
//! blockers, transactional slot release and notification, idempotency.

use crate::db::auto_queue::run_completion_barrier_tests::{COMPLETION_BARRIER, CompletionBarrier};
use crate::db::auto_queue::runs::{RunCompletionBlockedReason, RunCompletionOutcome};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::auto_queue::transactions::finalize_run_if_ready_pg;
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
    pool
}

async fn seed_entry(pool: &PgPool, entry_id: &str, status: &str) {
    let card_id = format!("card-{entry_id}");
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id)
         VALUES ($1, $1, 'in_progress', 'agent-1')",
    )
    .bind(&card_id)
    .execute(pool)
    .await
    .expect("seed card");
    sqlx::query(
        "INSERT INTO auto_queue_entries (id, run_id, kanban_card_id, agent_id, status)
         VALUES ($1, 'run-1', $2, 'agent-1', $3)",
    )
    .bind(entry_id)
    .bind(&card_id)
    .bind(status)
    .execute(pool)
    .await
    .expect("seed entry");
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

async fn set_grace(pool: &PgPool, offset_seconds: f64) {
    sqlx::query(
        "UPDATE auto_queue_runs
         SET phase_gate_grace_until = NOW() + make_interval(secs => $1)
         WHERE id = 'run-1'",
    )
    .bind(offset_seconds)
    .execute(pool)
    .await
    .expect("set grace window");
}

fn blocked(reason: RunCompletionBlockedReason) -> RunCompletionOutcome {
    RunCompletionOutcome::Blocked(reason)
}

async fn paused_completion(
    pool: &PgPool,
    point: &'static str,
) -> (
    tokio::task::JoinHandle<Result<RunCompletionOutcome, String>>,
    std::sync::Arc<tokio::sync::Notify>,
) {
    let barrier = CompletionBarrier {
        point,
        reached: Default::default(),
        resume: Default::default(),
    };
    let writer_pool = pool.clone();
    let writer_barrier = barrier.clone();
    let writer = tokio::spawn(COMPLETION_BARRIER.scope(writer_barrier, async move {
        finalize_run_if_ready_pg(&writer_pool, "run-1").await
    }));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        barrier.reached.notified(),
    )
    .await
    .expect("writer reaches readiness barrier");
    (writer, barrier.resume)
}

async fn assert_completion_blocked(
    pool: &PgPool,
    writer: tokio::task::JoinHandle<Result<RunCompletionOutcome, String>>,
    resume: std::sync::Arc<tokio::sync::Notify>,
    reason: RunCompletionBlockedReason,
) {
    resume.notify_one();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), writer)
        .await
        .expect("writer finishes after the barrier opens")
        .expect("join writer")
        .expect("writer result");
    assert_eq!(outcome, blocked(reason));
    assert_eq!(run_status(pool, "run-1").await, "active");
    assert_eq!(slot_run(pool).await.as_deref(), Some("run-1"));
    assert_eq!(outbox_count(pool).await, 0);
}

// The policy grace writer commits on the run row after the finalizer read it; the final
// UPDATE re-reads grace and refuses, and completion follows once the window lapses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grace_writer_committed_after_grace_read_blocks_completion_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = setup_pool(&pg_db).await;
    seed_entry(&pool, "entry-done", "failed").await;
    let engine = crate::krx_db_b_tests::run_admission_pg::policy_engine(&pool);
    let (completion, resume) = paused_completion(&pool, "grace_read").await;
    let opened = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::krx_db_b_tests::run_admission_pg::begin_grace(&engine, "run-1"),
    )
    .await
    .expect("grace writer commits while the finalizer is paused")
    .expect("join grace writer");
    assert_eq!(opened, "true");
    let graced: bool = sqlx::query_scalar(
        "SELECT phase_gate_grace_until > NOW() FROM auto_queue_runs WHERE id = 'run-1'",
    )
    .fetch_one(&pool)
    .await
    .expect("read grace window");
    assert!(graced, "grace writer left no open window");
    assert_completion_blocked(
        &pool,
        completion,
        resume,
        RunCompletionBlockedReason::PhaseGateGraceWindow,
    )
    .await;

    set_grace(&pool, -1.0).await;
    assert_eq!(
        finalize_run_if_ready_pg(&pool, "run-1")
            .await
            .expect("completion after grace lapses"),
        RunCompletionOutcome::Completed
    );
    assert_eq!(run_status(&pool, "run-1").await, "completed");
    assert_eq!(slot_run(&pool).await, None);
    assert_eq!(outbox_count(&pool).await, 1);
    // Like the other policy-engine PG tests, drop the database without closing the pool.
    drop(engine);
    pg_db.drop().await;
}

/// Contract: run status, slot release and the completion notification commit
/// together; a failed notification leaves the slot owned and the run active.
#[tokio::test]
async fn completion_rolls_back_slot_release_when_notification_fails_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = setup_pool(&pg_db).await;
    seed_entry(&pool, "entry-done", "failed").await;
    sqlx::query(
        "CREATE FUNCTION reject_outbox_insert() RETURNS trigger AS $$
         BEGIN RAISE EXCEPTION 'outbox rejected by test'; END $$ LANGUAGE plpgsql",
    )
    .execute(&pool)
    .await
    .expect("create reject function");
    sqlx::query(
        "CREATE TRIGGER reject_outbox BEFORE INSERT ON message_outbox
         FOR EACH ROW EXECUTE FUNCTION reject_outbox_insert()",
    )
    .execute(&pool)
    .await
    .expect("install reject trigger");

    let error = finalize_run_if_ready_pg(&pool, "run-1")
        .await
        .expect_err("notification failure must fail completion");
    assert!(error.contains("outbox rejected by test"), "{error}");
    assert_eq!(run_status(&pool, "run-1").await, "active");
    assert_eq!(slot_run(&pool).await.as_deref(), Some("run-1"));
    assert_eq!(outbox_count(&pool).await, 0);

    sqlx::query("DROP TRIGGER reject_outbox ON message_outbox")
        .execute(&pool)
        .await
        .expect("drop reject trigger");
    assert_eq!(
        finalize_run_if_ready_pg(&pool, "run-1")
            .await
            .expect("completion after trigger removal"),
        RunCompletionOutcome::Completed
    );
    assert_eq!(run_status(&pool, "run-1").await, "completed");
    assert_eq!(slot_run(&pool).await, None);
    assert_eq!(outbox_count(&pool).await, 1);

    pool.close().await;
    pg_db.drop().await;
}
