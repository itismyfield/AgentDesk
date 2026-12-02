//! Completion against writers that add a new blocker to the same run: whichever takes
//! `aq_run:<run_id>` first wins, and a writer that loses to a completion refuses.

use crate::test_support::wait::poll_within;
use std::time::Duration;

use sqlx::{PgPool, Postgres, Transaction};

use crate::db::auto_queue::phase_gates::{PhaseGateStateWrite, save_phase_gate_state_on_pg};
use crate::db::auto_queue::runs::RunCompletionOutcome;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::auto_queue::{ENTRY_STATUS_PENDING, EntryStatusUpdateOptions};
use crate::services::auto_queue::transactions::finalize_run_if_ready_on_pg_tx;
use crate::services::auto_queue::transactions::update_entry_status_on_pg;

const DEADLINE: Duration = Duration::from_secs(5);

async fn setup_pool(pg_db: &TestPostgresDb, run_status: &str) -> PgPool {
    let pool = pg_db.connect_and_migrate_with_max_connections(6).await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('agent-1', 'Agent 1', 'claude', '123')",
    )
    .execute(&pool)
    .await
    .expect("seed agent");
    sqlx::query(
        "INSERT INTO auto_queue_runs (id, repo, agent_id, status)
         VALUES ('run-1', 'repo-1', 'agent-1', $1)",
    )
    .bind(run_status)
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

async fn seed_card(pool: &PgPool, card_id: &str) {
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id, repo_id)
         VALUES ($1, $1, 'ready', 'agent-1', 'repo-1')",
    )
    .bind(card_id)
    .execute(pool)
    .await
    .expect("seed card");
}

async fn seed_entry(pool: &PgPool, entry_id: &str, status: &str) {
    let card_id = format!("card-{entry_id}");
    seed_card(pool, &card_id).await;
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

async fn scalar_i64(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar::<_, i64>(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

async fn run_status(pool: &PgPool, run_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM auto_queue_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("run status")
}

async fn entry_status(pool: &PgPool, entry_id: &str) -> String {
    sqlx::query_scalar("SELECT status FROM auto_queue_entries WHERE id = $1")
        .bind(entry_id)
        .fetch_one(pool)
        .await
        .expect("entry status")
}

async fn slot_run(pool: &PgPool) -> Option<String> {
    sqlx::query_scalar(
        "SELECT assigned_run_id FROM auto_queue_slots WHERE agent_id = 'agent-1' AND slot_index = 0",
    )
    .fetch_one(pool)
    .await
    .expect("slot assignment")
}

/// The canonical finalizer has completed run-1 in a transaction that is still open.
async fn uncommitted_completion(pool: &PgPool) -> Transaction<'static, Postgres> {
    let mut completion = pool.begin().await.expect("begin completion");
    assert_eq!(
        finalize_run_if_ready_on_pg_tx(&mut completion, "run-1")
            .await
            .expect("complete run-1"),
        RunCompletionOutcome::Completed
    );
    completion
}

/// True once a backend of this database waits on a lock; false if `task` finished first.
pub(crate) async fn lock_waiter_sample<T>(
    pool: &PgPool,
    task: &tokio::task::JoinHandle<T>,
) -> Result<bool, String> {
    let waiting = scalar_i64(
        pool,
        "SELECT COUNT(*)::BIGINT FROM pg_stat_activity
         WHERE datname = current_database() AND wait_event_type = 'Lock'",
    )
    .await;
    if waiting > 0 {
        return Ok(true);
    }
    if task.is_finished() {
        return Ok(false);
    }
    Err("writer neither waited nor finished".into())
}

async fn join<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(DEADLINE, task)
        .await
        .expect("writer finishes before the deadline")
        .expect("join writer")
}

fn reopen(
    pool: &PgPool,
) -> tokio::task::JoinHandle<Result<crate::db::auto_queue::EntryStatusUpdateResult, String>> {
    let pool = pool.clone();
    tokio::spawn(async move {
        update_entry_status_on_pg(
            &pool,
            "entry-1",
            ENTRY_STATUS_PENDING,
            "manual_update",
            &EntryStatusUpdateOptions::default(),
        )
        .await
    })
}

fn save_gate(
    pool: &PgPool,
    status: &str,
    dispatch_ids: Vec<String>,
) -> tokio::task::JoinHandle<Result<crate::db::auto_queue::phase_gates::PhaseGateSaveResult, String>>
{
    let pool = pool.clone();
    let state = PhaseGateStateWrite {
        status: status.to_string(),
        dispatch_ids,
        ..Default::default()
    };
    tokio::spawn(async move { save_phase_gate_state_on_pg(&pool, "run-1", 0, &state).await })
}

/// The completion held: run completed, its slot released and announced once, no blocker added.
async fn assert_completed_without_new_blocker(pool: &PgPool) {
    assert_eq!(run_status(pool, "run-1").await, "completed");
    assert_eq!(slot_run(pool).await, None);
    assert_eq!(
        scalar_i64(pool, "SELECT COUNT(*)::BIGINT FROM message_outbox").await,
        1
    );
    assert_eq!(
        scalar_i64(
            pool,
            "SELECT COUNT(*)::BIGINT FROM auto_queue_entries
             WHERE run_id = 'run-1' AND status IN ('pending', 'dispatched', 'user_cancelled')",
        )
        .await,
        0
    );
    assert_eq!(
        scalar_i64(
            pool,
            "SELECT COUNT(*)::BIGINT FROM auto_queue_phase_gates WHERE run_id = 'run-1'",
        )
        .await,
        0
    );
}

/// Contract: reopening a failed/skipped entry while a completion of its run is still
/// uncommitted waits for that completion, then refuses instead of reviving the run's work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entry_reopen_waits_for_uncommitted_completion_and_refuses_pg() {
    for from_status in ["failed", "skipped"] {
        let pg_db = TestPostgresDb::create().await;
        let pool = setup_pool(&pg_db, "active").await;
        seed_entry(&pool, "entry-1", from_status).await;
        let completion = uncommitted_completion(&pool).await;
        let writer = reopen(&pool);
        let waited = poll_within(
            async || lock_waiter_sample(&pool, &writer).await,
            DEADLINE,
            "PostgreSQL lock waiter",
        )
        .await
        .unwrap();
        completion.commit().await.expect("commit completion");

        let result = join(writer).await;
        assert_completed_without_new_blocker(&pool).await;
        let error = result.expect_err("reopen after completion is refused");
        assert!(
            error.contains("run is completed: refusing to reopen"),
            "{error}"
        );
        assert_eq!(entry_status(&pool, "entry-1").await, from_status);
        assert!(
            waited,
            "{from_status} reopen did not wait for the completion"
        );
        pool.close().await;
        pg_db.drop().await;
    }
}

/// Contract: a dispatch-free pending/failed gate save waits for an uncommitted completion
/// of its run and then refuses to leave a gate on the completed run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entryless_gate_save_waits_for_uncommitted_completion_and_refuses_pg() {
    for gate_status in ["pending", "failed"] {
        let pg_db = TestPostgresDb::create().await;
        let pool = setup_pool(&pg_db, "active").await;
        seed_entry(&pool, "entry-done", "failed").await;
        let completion = uncommitted_completion(&pool).await;
        let writer = save_gate(&pool, gate_status, Vec::new());
        let waited = poll_within(
            async || lock_waiter_sample(&pool, &writer).await,
            DEADLINE,
            "PostgreSQL lock waiter",
        )
        .await
        .unwrap();
        completion.commit().await.expect("commit completion");

        let result = join(writer).await;
        assert_completed_without_new_blocker(&pool).await;
        let error = result.expect_err("gate save after completion is refused");
        assert!(
            error.contains("run is completed: refusing to save"),
            "{error}"
        );
        assert!(
            waited,
            "{gate_status} gate save did not wait for the completion"
        );
        pool.close().await;
        pg_db.drop().await;
    }
}

pub(crate) fn policy_engine(pool: &PgPool) -> crate::engine::PolicyEngine {
    let mut config = crate::config::Config::default();
    config.policies.dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policies");
    config.policies.hot_reload = false;
    crate::engine::PolicyEngine::new_with_pg(
        &config,
        Some(pool.clone()),
        crate::services::discord::health::slot_row_host_refusal,
    )
    .expect("create policy engine")
}

pub(crate) fn begin_grace(
    engine: &crate::engine::PolicyEngine,
    run_id: &'static str,
) -> tokio::task::JoinHandle<String> {
    let engine = engine.clone();
    tokio::task::spawn_blocking(move || {
        engine
            .eval_js::<String>(&format!(
                r#"String(require("./lib/auto-queue-phase-gate").beginPhaseGateGraceWindow("{run_id}"))"#
            ))
            .expect("run beginPhaseGateGraceWindow")
    })
}
