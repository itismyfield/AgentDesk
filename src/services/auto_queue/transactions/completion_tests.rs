//! Run-completion notice acceptance: observation points under config reload, one tx for the
//! completing writes and every notice, census metadata failures and racing callers.

use super::{finalize_run_if_ready_on_pg_tx, finalize_run_if_ready_pg};
use crate::db::auto_queue::{
    ENTRY_STATUS_SKIPPED, EntryStatusUpdateOptions, PhaseGateReconciliation, PhaseGateStateWrite,
    RunCompletionOutcome, pause_run_on_pg, save_phase_gate_state_on_pg,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::auto_queue::cancel_run::terminalize_selected_runs_on_pg_tx_for_test;
use crate::services::auto_queue::transactions::{
    CompletionEffect, consume_native_dispatch_completion_pg as consume_marker,
    reconcile_phase_gate_for_terminal_dispatch_on_pg_tx, repair_phase_gates_for_run_on_pg,
};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use serde_json::{Value, json};
use sqlx::PgPool;

struct Isolation {
    _guards: [crate::config::TestEnvVarGuard; 2],
    _live: crate::config_live_reload::TestLiveGuard,
    _root: tempfile::TempDir,
}

impl Isolation {
    /// `None` leaves the live snapshot uninstalled.
    fn new(config: Option<crate::config::Config>) -> Self {
        let live = crate::config_live_reload::test_live_guard(
            crate::config::test_env_lock::acquire_shared_test_env_lock(),
        );
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.yaml");
        std::fs::write(&path, "server: {}\n").unwrap();
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let guards = [
            set("AGENTDESK_ROOT_DIR", root.path()),
            set("AGENTDESK_CONFIG", &path),
        ];
        if let Some(config) = config {
            crate::config_live_reload::install(config);
        }
        Self {
            _guards: guards,
            _live: live,
            _root: root,
        }
    }
}

/// `system_agent` adds an agent whose id equals the notice source, which withholds the census.
fn config(default_provider: &str, system_agent: bool) -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.onboarding.default_provider = Some(default_provider.to_string());
    if system_agent {
        config
            .agents
            .push(serde_json::from_value(json!({"id": "system", "name": "collision"})).unwrap());
    }
    config
}

/// One completable run whose slot is held. `channels` are legacy-primary agents (provider
/// NULL), each owning one finished entry; with one channel the run's own agent is the target.
async fn completable_run(label: &str, channels: &[&str]) -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(6).await;
    for (index, channel) in channels.iter().enumerate() {
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id)
             VALUES ($1, $1, NULL, $2)",
        )
        .bind(format!("agent-{index}"))
        .bind(channel)
        .execute(&pool)
        .await
        .unwrap();
    }
    let run_agent = (channels.len() == 1).then_some("agent-0");
    sqlx::query(
        "INSERT INTO auto_queue_runs (id, repo, agent_id, status)
         VALUES ('run-1', $1, $2, 'active')",
    )
    .bind(label)
    .bind(run_agent)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auto_queue_slots
            (agent_id, slot_index, assigned_run_id, assigned_thread_group, thread_id_map)
         VALUES ('agent-0', 0, 'run-1', 0, CAST('{}' AS jsonb))",
    )
    .execute(&pool)
    .await
    .unwrap();
    for index in 0..channels.len() {
        seed_entry(
            &pool,
            &format!("entry-{index}"),
            &format!("agent-{index}"),
            "done",
        )
        .await;
    }
    (db, pool)
}

async fn seed_entry(pool: &PgPool, entry_id: &str, agent_id: &str, status: &str) {
    let card_id = format!("card-{entry_id}");
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id)
         VALUES ($1, $1, 'in_progress', $2)",
    )
    .bind(&card_id)
    .bind(agent_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO auto_queue_entries (id, run_id, kanban_card_id, agent_id, status)
         VALUES ($1, 'run-1', $2, $3, $4)",
    )
    .bind(entry_id)
    .bind(&card_id)
    .bind(agent_id)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

fn gate_context() -> Value {
    let mut gate = crate::phase_gate::resolve_declaration_value("pr-confirm").unwrap();
    gate["run_id"] = json!("run-1");
    gate["batch_phase"] = json!(0);
    json!({"phase_gate": gate})
}

async fn seed_dispatch(pool: &PgPool, id: &str, kind: &str, status: &str, context: Value) {
    let result = json!({
        "verdict": "phase_gate_passed",
        "checks": {"merge_verified": "pass", "issue_closed": "pass", "build_passed": "pass"}
    });
    sqlx::query(
        "INSERT INTO task_dispatches (id, to_agent_id, dispatch_type, status, context, result)
         VALUES ($1, 'agent-0', $2, $3, CAST($4 AS jsonb), CAST($5 AS jsonb))",
    )
    .bind(id)
    .bind(kind)
    .bind(status)
    .bind(context.to_string())
    .bind(result.to_string())
    .execute(pool)
    .await
    .unwrap();
}

async fn publish_gate(pool: &PgPool, ids: &[&str], status: &str, final_phase: bool) {
    sqlx::query(
        "UPDATE auto_queue_runs SET phase_gate_grace_until = NOW() + INTERVAL '30 seconds'
         WHERE id = 'run-1' AND status <> 'completed'",
    )
    .execute(pool)
    .await
    .unwrap();
    save_phase_gate_state_on_pg(
        pool,
        "run-1",
        0,
        &PhaseGateStateWrite {
            status: status.to_string(),
            anchor_card_id: Some("card-entry-0".to_string()),
            dispatch_ids: ids.iter().map(|id| id.to_string()).collect(),
            final_phase,
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn gate_state(pool: &PgPool) -> (bool, i64) {
    sqlx::query_as(
        "SELECT phase_gate_grace_until IS NOT NULL,
                (SELECT COUNT(*) FROM auto_queue_phase_gates WHERE run_id = r.id AND phase = 0)
         FROM auto_queue_runs r WHERE id = 'run-1'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn seed_marker(pool: &PgPool, id: &str, value: &str) {
    sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
        .bind(format!("reconcile_dispatch:{id}"))
        .bind(value)
        .execute(pool)
        .await
        .unwrap();
}

async fn marker_value(pool: &PgPool, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind(format!("reconcile_dispatch:{id}"))
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn reconcile_gate(pool: &PgPool, id: &str) -> PhaseGateReconciliation {
    let mut tx = pool.begin().await.unwrap();
    let (status, context, result): (String, String, String) = sqlx::query_as(
        "SELECT status, context::text, result::text FROM task_dispatches WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let outcome = reconcile_phase_gate_for_terminal_dispatch_on_pg_tx(
        &mut tx,
        id,
        &status,
        Some(&context),
        Some(&result),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    outcome
}

#[tokio::test]
async fn persisted_final_gate_completes_during_grace_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("final gate", &["7353401", "7353402"]).await;
    let context = gate_context();
    assert!(context["phase_gate"].get("final_phase").is_none());
    seed_dispatch(&pool, "gate-a", "phase-gate", "completed", context).await;
    publish_gate(&pool, &["gate-a"], "pending", true).await;

    let outcome = reconcile_gate(&pool, "gate-a").await;
    assert_eq!(
        run_state(&pool).await,
        ("completed".to_string(), None),
        "{outcome:?}"
    );
    assert!(matches!(
        outcome,
        PhaseGateReconciliation::Cleared {
            final_phase: true,
            run_finalized: true,
            ..
        }
    ));
    assert_eq!(gate_state(&pool).await, (false, 0));
    let targets: Vec<_> = notices(&pool).await.into_iter().map(|n| n.0).collect();
    assert_eq!(targets, ["channel:7353401", "channel:7353402"]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn final_gate_repair_accepts_context_after_failed_gate_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("repair", &["7353401"]).await;
    let mut context = gate_context();
    context["phase_gate"]["final_phase"] = json!(true);
    seed_dispatch(&pool, "gate-a", "phase-gate", "completed", context).await;
    publish_gate(&pool, &["gate-a"], "failed", false).await;
    assert!(pause_run_on_pg(&pool, "run-1").await.unwrap());
    assert_eq!(
        reconcile_gate(&pool, "gate-a").await,
        PhaseGateReconciliation::AlreadyFailed
    );
    assert_eq!(gate_state(&pool).await, (true, 1));

    let repair = repair_phase_gates_for_run_on_pg(&pool, "run-1", Default::default())
        .await
        .unwrap();
    assert_eq!(repair.cleared_gates, 1);
    assert!(repair.outcomes[0].run_resumed && repair.outcomes[0].run_finalized);
    assert_eq!(gate_state(&pool).await, (false, 0));
    assert_eq!(run_state(&pool).await, ("completed".to_string(), None));
    assert_eq!(notices(&pool).await.len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn late_final_gate_preserves_terminal_run_and_notices_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    for terminal in ["completed", "cancelled"] {
        let (db, pool) = completable_run(terminal, &["7353401"]).await;
        if terminal == "completed" {
            assert_eq!(
                finalize_run_if_ready_pg(&pool, "run-1").await.unwrap(),
                RunCompletionOutcome::Completed
            );
        } else {
            let mut tx = pool.begin().await.unwrap();
            terminalize_selected_runs_on_pg_tx_for_test(
                &mut tx,
                &["run-1".to_string()],
                "auto_queue_cancel",
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        let before = notices(&pool).await;
        seed_dispatch(&pool, "gate-a", "phase-gate", "completed", gate_context()).await;
        seed_dispatch(
            &pool,
            "gate-b",
            "release-check",
            "completed",
            gate_context(),
        )
        .await;
        seed_marker(&pool, "gate-b", "gate-b").await;
        publish_gate(&pool, &["gate-a", "gate-b"], "passed", true).await;
        assert!(matches!(
            reconcile_gate(&pool, "gate-a").await,
            PhaseGateReconciliation::Cleared {
                run_resumed: false,
                run_finalized: true,
                ..
            }
        ));
        assert_eq!(
            consume_marker(&pool, "gate-b").await.unwrap(),
            CompletionEffect::Obsolete
        );
        assert_eq!(marker_value(&pool, "gate-b").await, None);
        assert_eq!(run_state(&pool).await, (terminal.to_string(), None));
        assert_eq!(notices(&pool).await, before);
        pool.close().await;
        db.drop().await;
    }
}

#[tokio::test]
async fn gate_pass_respects_siblings_grace_and_run_blockers_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    for case in [
        "sibling",
        "nonfinal",
        "pending",
        "user_cancelled",
        "other_gate",
    ] {
        let (db, pool) = completable_run(case, &["7353401"]).await;
        seed_dispatch(&pool, "gate-a", "phase-gate", "completed", gate_context()).await;
        let mut ids = vec!["gate-a"];
        match case {
            "sibling" => {
                seed_dispatch(&pool, "gate-b", "phase-gate", "pending", gate_context()).await;
                ids.push("gate-b");
            }
            "other_gate" => {
                save_phase_gate_state_on_pg(&pool, "run-1", 1, &PhaseGateStateWrite::default())
                    .await
                    .unwrap();
            }
            "nonfinal" => {}
            status => seed_entry(&pool, "blocked", "agent-0", status).await,
        }
        publish_gate(&pool, &ids, "pending", case != "nonfinal").await;
        let outcome = reconcile_gate(&pool, "gate-a").await;
        if case == "sibling" {
            assert!(matches!(
                outcome,
                PhaseGateReconciliation::AwaitingSiblings {
                    pending_count: 1,
                    ..
                }
            ));
            assert_eq!(gate_state(&pool).await, (true, 2));
        } else {
            assert!(matches!(
                outcome,
                PhaseGateReconciliation::Cleared {
                    run_finalized: false,
                    ..
                }
            ));
            assert_eq!(gate_state(&pool).await, (case == "nonfinal", 0));
        }
        assert_eq!(
            run_state(&pool).await,
            ("active".to_string(), Some("run-1".to_string())),
            "{case}"
        );
        assert!(notices(&pool).await.is_empty());
        pool.close().await;
        db.drop().await;
    }
}

/// Row trigger on `message_outbox` that runs `action` for rows whose target is `target`.
async fn outbox_trigger(pool: &PgPool, name: &str, timing: &str, target: &str, action: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {name}() RETURNS trigger AS $$
         BEGIN
             IF NEW.target = '{target}' THEN {action}; END IF;
             RETURN NEW;
         END $$ LANGUAGE plpgsql"
    )))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER {name} {timing} ON message_outbox
         FOR EACH ROW EXECUTE FUNCTION {name}()"
    )))
    .execute(pool)
    .await
    .unwrap();
}

fn spawn_finalize(pool: &PgPool) -> tokio::task::JoinHandle<Result<RunCompletionOutcome, String>> {
    let pool = pool.clone();
    tokio::spawn(async move { finalize_run_if_ready_pg(&pool, "run-1").await })
}

/// `(target, provider_hint, body_census)` of every notice, by target.
async fn notices(pool: &PgPool) -> Vec<(String, Option<String>, Option<Value>)> {
    sqlx::query_as::<_, (String, Option<Value>, Option<Value>)>(
        "SELECT target, session_notice, body_census FROM message_outbox ORDER BY target, id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(target, designation, census)| {
        let hint =
            designation.and_then(|value| value["provider_hint"].as_str().map(str::to_string));
        (target, hint, census)
    })
    .collect()
}

async fn run_state(pool: &PgPool) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT r.status, s.assigned_run_id
           FROM auto_queue_runs r, auto_queue_slots s
          WHERE r.id = 'run-1' AND s.agent_id = 'agent-0' AND s.slot_index = 0",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The notice targets are read after the completing UPDATE: a channel change that commits
/// while that UPDATE waits on the run row reaches the notice.
#[tokio::test]
async fn completion_notice_reads_targets_after_the_completing_update_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("targets", &["7353151"]).await;
    let mut row_lock = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM auto_queue_runs WHERE id = 'run-1' FOR UPDATE")
        .execute(&mut *row_lock)
        .await
        .unwrap();
    let finalizer = spawn_finalize(&pool);
    await_table_waiter_on_rows(&pool).await;
    sqlx::query("UPDATE agents SET discord_channel_id = '7353152' WHERE id = 'agent-0'")
        .execute(&pool)
        .await
        .unwrap();
    row_lock.commit().await.unwrap();

    let outcome = await_within(finalizer, WAIT_CAP).await.unwrap().unwrap();
    assert_eq!(outcome, RunCompletionOutcome::Completed);
    let targets: Vec<_> = notices(&pool).await.into_iter().map(|n| n.0).collect();
    assert_eq!(targets, vec!["channel:7353152".to_string()]);
    pool.close().await;
    db.drop().await;
}

/// Waits until some session is parked on a row lock (`transactionid` wait).
async fn await_table_waiter_on_rows(pool: &PgPool) {
    await_within(
        async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks
                                     WHERE NOT granted AND locktype = 'transactionid')",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                if waiting {
                    return;
                }
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await
}

/// The completing UPDATE, slot release and every notice share one tx on one backend; a
/// failed second INSERT leaves none of them.
#[tokio::test]
async fn completion_and_every_notice_commit_or_roll_back_together_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("one tx", &["7353401", "7353402"]).await;
    sqlx::query("CREATE TABLE notice_probe (target TEXT, pid INT, xid BIGINT)")
        .execute(&pool)
        .await
        .unwrap();
    outbox_trigger(
        &pool,
        "probe_insert",
        "AFTER INSERT",
        "channel:7353401",
        "INSERT INTO notice_probe VALUES (NEW.target, pg_backend_pid(), txid_current())",
    )
    .await;
    outbox_trigger(
        &pool,
        "reject_second",
        "BEFORE INSERT",
        "channel:7353402",
        "IF NOT EXISTS (SELECT 1 FROM notice_probe WHERE xid = txid_current()) THEN
             RAISE EXCEPTION 'first notice missing';
         END IF;
         RAISE EXCEPTION 'second notice rejected by test'",
    )
    .await;

    let error = finalize_run_if_ready_pg(&pool, "run-1")
        .await
        .expect_err("a failed notice fails the completion");
    assert!(error.contains("second notice rejected by test"), "{error}");
    assert_eq!(
        run_state(&pool).await,
        ("active".to_string(), Some("run-1".to_string()))
    );
    assert!(notices(&pool).await.is_empty());
    let probes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notice_probe")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        probes, 0,
        "the first notice rolled back with the completion"
    );

    sqlx::query("ALTER TABLE message_outbox DISABLE TRIGGER reject_second")
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    let (pid, xid): (i32, i64) = sqlx::query_as("SELECT pg_backend_pid(), txid_current()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        finalize_run_if_ready_on_pg_tx(&mut tx, "run-1")
            .await
            .unwrap(),
        RunCompletionOutcome::Completed
    );
    let probe: (i32, i64) = sqlx::query_as("SELECT pid, xid FROM notice_probe")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        probe,
        (pid, xid),
        "the notice INSERT ran on the caller's backend and tx"
    );
    assert_eq!(
        run_state(&pool).await.0,
        "active",
        "nothing is visible before commit"
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        run_state(&pool).await,
        ("active".to_string(), Some("run-1".to_string()))
    );
    assert!(notices(&pool).await.is_empty());

    sqlx::query("ALTER TABLE message_outbox ENABLE TRIGGER reject_second")
        .execute(&pool)
        .await
        .unwrap();
    seed_dispatch(&pool, "gate-a", "phase-gate", "completed", gate_context()).await;
    publish_gate(&pool, &["gate-a"], "pending", true).await;
    seed_marker(&pool, "gate-a", "gate-a").await;
    sqlx::query(
        "INSERT INTO kv_meta (key, value)
         VALUES ('phase_gate_failure:card-entry-0:0', '2'), ('phase_gate_failure:card-entry-1:0', '1')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let error = consume_marker(&pool, "gate-a").await.unwrap_err();
    assert!(
        error.to_string().contains("second notice rejected by test"),
        "{error}"
    );
    assert!(notices(&pool).await.is_empty());
    assert_eq!(gate_state(&pool).await, (true, 1));
    assert_eq!(
        run_state(&pool).await,
        ("active".to_string(), Some("run-1".to_string()))
    );
    assert_eq!(
        marker_value(&pool, "gate-a").await.as_deref(),
        Some("gate-a"),
        "second notice rejection must preserve the completion marker"
    );
    assert_eq!(failure_counts(&pool).await, ["2", "1"]);

    sqlx::query("DROP TRIGGER reject_second ON message_outbox")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        consume_marker(&pool, "gate-a").await.unwrap(),
        CompletionEffect::NativeFinalized
    );
    assert_eq!(gate_state(&pool).await, (false, 0));
    assert_eq!(run_state(&pool).await, ("completed".to_string(), None));
    assert_eq!(marker_value(&pool, "gate-a").await, None);
    assert_eq!(failure_counts(&pool).await, ["1"]);
    let delivered = notices(&pool).await;
    let targets: Vec<_> = delivered.iter().map(|n| n.0.as_str()).collect();
    assert_eq!(targets, ["channel:7353401", "channel:7353402"]);
    assert_eq!(
        consume_marker(&pool, "gate-a").await.unwrap(),
        CompletionEffect::NotClaimed
    );
    assert_eq!(notices(&pool).await, delivered);
    pool.close().await;
    db.drop().await;
}

async fn failure_counts(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT value FROM kv_meta WHERE starts_with(key, 'phase_gate_failure:') ORDER BY key",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn marker_claim_skips_locked_or_mismatched_rows_and_consumes_obsolete_once_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("claim", &["7353401"]).await;
    for status in ["failed", "cancelled"] {
        seed_dispatch(&pool, status, "phase-gate", status, gate_context()).await;
    }
    for id in ["failed", "cancelled", "missing"] {
        seed_marker(&pool, id, id).await;
    }
    seed_marker(&pool, "mismatch", "failed").await;
    for lock in [
        "SELECT id FROM task_dispatches WHERE id = 'failed' FOR UPDATE",
        "SELECT key FROM kv_meta WHERE key = 'reconcile_dispatch:failed' FOR UPDATE",
    ] {
        let mut owner = pool.begin().await.unwrap();
        sqlx::query(lock).fetch_one(&mut *owner).await.unwrap();
        assert_eq!(
            await_within(consume_marker(&pool, "failed"), WAIT_CAP)
                .await
                .unwrap(),
            CompletionEffect::NotClaimed
        );
        assert_eq!(
            marker_value(&pool, "failed").await.as_deref(),
            Some("failed")
        );
        owner.rollback().await.unwrap();
    }
    assert_eq!(
        consume_marker(&pool, "mismatch").await.unwrap(),
        CompletionEffect::NotClaimed
    );
    for id in ["failed", "cancelled", "missing"] {
        assert_eq!(
            consume_marker(&pool, id).await.unwrap(),
            CompletionEffect::Obsolete
        );
        assert_eq!(marker_value(&pool, id).await, None);
        assert_eq!(
            consume_marker(&pool, id).await.unwrap(),
            CompletionEffect::NotClaimed
        );
    }
    assert_eq!(
        marker_value(&pool, "mismatch").await.as_deref(),
        Some("failed")
    );
    assert!(notices(&pool).await.is_empty());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn standard_and_custom_sibling_markers_settle_independently_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    for (first, second) in [("standard", "custom"), ("custom", "standard")] {
        let (db, pool) = completable_run(first, &["7353401", "7353402"]).await;
        for (id, kind) in [("standard", "phase-gate"), ("custom", "release-check")] {
            seed_dispatch(&pool, id, kind, "completed", gate_context()).await;
            seed_marker(&pool, id, id).await;
        }
        publish_gate(&pool, &[first, second], "pending", true).await;
        assert_eq!(
            consume_marker(&pool, first).await.unwrap(),
            CompletionEffect::NativeFinalized,
            "{first}"
        );
        assert_eq!(gate_state(&pool).await, (false, 0));
        assert_eq!(run_state(&pool).await, ("completed".to_string(), None));
        assert_eq!(marker_value(&pool, first).await, None);
        assert_eq!(marker_value(&pool, second).await.as_deref(), Some(second));
        let delivered = notices(&pool).await;
        let targets: Vec<_> = delivered.iter().map(|n| n.0.as_str()).collect();
        assert_eq!(targets, ["channel:7353401", "channel:7353402"]);

        let effect = consume_marker(&pool, second).await.unwrap();
        let remaining = marker_value(&pool, second).await;
        assert_eq!(
            (effect, remaining),
            (CompletionEffect::Obsolete, None),
            "sibling {second} after {first}"
        );
        assert_eq!(notices(&pool).await, delivered);
        assert_eq!(run_state(&pool).await, ("completed".to_string(), None));
        pool.close().await;
        db.drop().await;
    }
}

#[tokio::test]
async fn stale_custom_marker_requires_terminal_run_and_no_other_owner_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("stale", &["7353401"]).await;
    let mut missing_run = gate_context();
    missing_run["phase_gate"]["run_id"] = json!("unknown");
    for (id, context) in [
        ("missing-run", missing_run),
        ("unclear", json!({"phase_gate": {"run_id": "run-1"}})),
        ("late", gate_context()),
        ("moved", gate_context()),
    ] {
        seed_dispatch(&pool, id, "release-check", "completed", context).await;
        seed_marker(&pool, id, id).await;
    }
    for id in ["missing-run", "unclear", "late"] {
        assert_eq!(
            consume_marker(&pool, id).await.unwrap(),
            CompletionEffect::CompatibilityPending
        );
        assert_eq!(marker_value(&pool, id).await.as_deref(), Some(id));
    }
    assert_eq!(
        finalize_run_if_ready_pg(&pool, "run-1").await.unwrap(),
        RunCompletionOutcome::Completed
    );
    let delivered = notices(&pool).await;
    save_phase_gate_state_on_pg(
        &pool,
        "run-1",
        1,
        &PhaseGateStateWrite {
            status: "passed".into(),
            dispatch_ids: vec!["moved".into()],
            final_phase: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        consume_marker(&pool, "moved").await.unwrap(),
        CompletionEffect::CompatibilityPending
    );
    assert_eq!(marker_value(&pool, "moved").await.as_deref(), Some("moved"));
    seed_dispatch(&pool, "owner", "phase-gate", "completed", gate_context()).await;
    publish_gate(&pool, &["owner"], "passed", true).await;
    assert_eq!(
        consume_marker(&pool, "late").await.unwrap(),
        CompletionEffect::CompatibilityPending
    );
    assert_eq!(gate_state(&pool).await, (false, 1));
    assert_eq!(marker_value(&pool, "late").await.as_deref(), Some("late"));
    assert_eq!(notices(&pool).await, delivered);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn compatibility_pending_retains_gate_and_marker_across_retries_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    for case in [
        "pending",
        "nonfinal",
        "blocked",
        "review",
        "review-decision",
        "implementation",
        "rework",
        "consultation",
    ] {
        let (db, pool) = completable_run(case, &["7353401"]).await;
        let kind = match case {
            "pending" | "nonfinal" | "blocked" => "phase-gate",
            _ => case,
        };
        let status = if case == "pending" {
            "pending"
        } else {
            "completed"
        };
        seed_dispatch(&pool, "gate-a", kind, status, gate_context()).await;
        if case == "blocked" {
            seed_entry(&pool, "blocked", "agent-0", "pending").await;
        }
        publish_gate(&pool, &["gate-a"], "pending", case != "nonfinal").await;
        seed_marker(&pool, "gate-a", "gate-a").await;
        for _ in 0..2 {
            assert_eq!(
                consume_marker(&pool, "gate-a").await.unwrap(),
                CompletionEffect::CompatibilityPending,
                "{case}"
            );
            assert_eq!(
                marker_value(&pool, "gate-a").await.as_deref(),
                Some("gate-a")
            );
            assert_eq!(gate_state(&pool).await, (true, 1));
            assert_eq!(
                run_state(&pool).await,
                ("active".to_string(), Some("run-1".to_string()))
            );
            assert!(notices(&pool).await.is_empty());
        }
        pool.close().await;
        db.drop().await;
    }
}

/// An entry writer whose try-lock loses to a waiting explicit completion leaves the run to it;
/// the run completes once, and a caller after a restart finds it terminal without a new notice.
#[tokio::test]
async fn racing_completion_callers_and_a_restart_queue_one_notice_pg() {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("two callers", &["7353601"]).await;
    seed_entry(&pool, "entry-last", "agent-0", "pending").await;
    let mut token = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('aq_run:' || 'run-1'))")
        .execute(&mut *token)
        .await
        .unwrap();
    let finalizer = spawn_finalize(&pool);
    await_within(
        async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks
                                     WHERE locktype = 'advisory' AND NOT granted)",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                if waiting {
                    return;
                }
                tokio::task::yield_now().await;
            }
        },
        WAIT_CAP,
    )
    .await;

    let skipped = crate::services::auto_queue::transactions::update_entry_status_on_pg(
        &pool,
        "entry-last",
        ENTRY_STATUS_SKIPPED,
        "test_racing_skip",
        &EntryStatusUpdateOptions::default(),
    )
    .await
    .unwrap();
    assert!(skipped.changed);
    assert_eq!(
        run_state(&pool).await.0,
        "active",
        "the contended entry writer defers"
    );
    assert!(notices(&pool).await.is_empty());
    token.commit().await.unwrap();
    assert_eq!(
        await_within(finalizer, WAIT_CAP).await.unwrap().unwrap(),
        RunCompletionOutcome::Completed
    );
    assert_eq!(run_state(&pool).await, ("completed".to_string(), None));
    assert_eq!(notices(&pool).await.len(), 1);

    pool.close().await;
    let restarted = db.connect_and_migrate().await;
    assert_eq!(
        finalize_run_if_ready_pg(&restarted, "run-1").await.unwrap(),
        RunCompletionOutcome::AlreadyTerminal
    );
    assert_eq!(notices(&restarted).await.len(), 1);
    restarted.close().await;
    db.drop().await;
}
