//! Run-completion notice acceptance: observation points under config reload, one tx for the
//! completing writes and every notice, census metadata failures and racing callers.

use super::{finalize_run_if_ready_on_pg_tx, finalize_run_if_ready_pg};
use crate::db::auto_queue::{ENTRY_STATUS_SKIPPED, EntryStatusUpdateOptions, RunCompletionOutcome};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::auto_queue::transactions::{
    CompletionEffect, consume_native_dispatch_completion_pg,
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
        "RAISE EXCEPTION 'second notice rejected by test'",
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

    sqlx::query("DROP TRIGGER reject_second ON message_outbox")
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
    pool.close().await;
    db.drop().await;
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

#[tokio::test]
async fn nonfinal_gate_keeps_replay_pg() -> anyhow::Result<()> {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(r#"INSERT INTO task_dispatches (id,status,dispatch_type,context) VALUES ('d','completed','phase-gate','{"phase_gate":{"run_id":"r","batch_phase":0,"next_phase":1}}');
            INSERT INTO kv_meta (key,value) VALUES ('reconcile_dispatch:d','d')"#).execute(&pool).await?;
    for _ in 0..2 {
        let effect = consume_native_dispatch_completion_pg(&pool, "d").await?;
        assert_eq!(effect, CompletionEffect::CompatibilityPending);
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

fn tick_engine(pool: &PgPool, policy: &str) -> anyhow::Result<crate::engine::PolicyEngine> {
    let dir = tempfile::tempdir()?;
    if !policy.is_empty() {
        std::fs::write(dir.path().join("auto-queue.js"), policy)?;
    }
    let mut config = crate::config::Config::default();
    config.policies.dir = dir.path().to_owned();
    config.policies.hot_reload = false;
    crate::engine::PolicyEngine::new_for_tick(&config, Some(pool.clone()), |_, _, _, _, _, _| {
        Box::pin(std::future::ready(None))
    })
}

async fn replay_ids(pool: &PgPool) -> anyhow::Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT value FROM kv_meta WHERE key = 'reconcile_dispatch:' || value ORDER BY value",
    )
    .fetch_all(pool)
    .await?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn completion_replay_retries_hook_and_deferred_activation_errors_pg() -> anyhow::Result<()> {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    sqlx::raw_sql(
        r#"INSERT INTO task_dispatches (id,status,dispatch_type,context)
           VALUES ('js','completed','phase-gate',NULL),
                  ('intent','completed','phase-gate','{"phase_gate":{"run_id":"gone","batch_phase":0,"next_phase":1}}');
           INSERT INTO kv_meta (key,value) SELECT 'reconcile_dispatch:' || id, id FROM task_dispatches"#,
    )
    .execute(&pool)
    .await?;
    let engine = tick_engine(
        &pool,
        r#"agentdesk.calls = {js:0, intent:0};
           agentdesk.registerPolicy({name:"auto-queue", priority:1, onDispatchCompleted:function(e) {
               if (agentdesk.calls[e.dispatch_id]++) return;
               if (e.dispatch_id === "js") throw new Error("hook failed");
               agentdesk.deferred = agentdesk.autoQueue.activate("gone").deferred;
           }});"#,
    )?;
    crate::dispatch::replay_marked_dispatch_completions_pg(&engine, &pool).await;
    assert!(engine.eval_js::<bool>("agentdesk.deferred")?);
    assert_eq!(replay_ids(&pool).await?, ["intent", "js"]);
    crate::dispatch::replay_marked_dispatch_completions_pg(&engine, &pool).await;
    assert!(replay_ids(&pool).await?.is_empty());
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn completion_replay_skips_locked_marker_and_retires_unowned_pg() -> anyhow::Result<()> {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let engine = tick_engine(&pool, "")?;
    sqlx::raw_sql(
        "INSERT INTO task_dispatches (id,status,dispatch_type)
         VALUES ('d','dispatched','phase-gate'), ('other','completed','pm-decision');
         INSERT INTO kv_meta (key,value) VALUES ('reconcile_dispatch:d','d'), ('reconcile_dispatch:other','other')",
    )
    .execute(&pool)
    .await?;
    let mut writer = pool.begin().await?;
    sqlx::raw_sql(
        "UPDATE task_dispatches SET status = 'completed' WHERE id = 'd';
         INSERT INTO kv_meta (key,value) VALUES ('reconcile_dispatch:d','d')
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
    )
    .execute(&mut *writer)
    .await?;
    await_within(
        crate::dispatch::replay_marked_dispatch_completions_pg(&engine, &pool),
        std::time::Duration::from_secs(5),
    )
    .await;
    writer.commit().await?;
    crate::dispatch::replay_marked_dispatch_completions_pg(&engine, &pool).await;
    assert_eq!(replay_ids(&pool).await?, ["d"]);
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn completion_replay_final_gate_during_grace_and_after_terminal_pg() -> anyhow::Result<()> {
    let _isolation = Isolation::new(Some(config("claude", false)));
    let (db, pool) = completable_run("final", &["7353602"]).await;
    let mut gate = crate::phase_gate::resolve_declaration_value("pr-confirm").unwrap();
    gate["run_id"] = json!("run-1");
    gate["batch_phase"] = json!(0);
    gate["final_phase"] = json!(true);
    sqlx::query(
        "UPDATE auto_queue_runs SET phase_gate_grace_until = NOW() + INTERVAL '30 seconds'
         WHERE id = 'run-1'",
    )
    .execute(&pool)
    .await?;
    for id in ["final", "late"] {
        sqlx::query(
            r#"INSERT INTO task_dispatches (id,status,dispatch_type,context,result)
               VALUES ($1,'completed','phase-gate',$2,
               '{"verdict":"phase_gate_passed","checks":{"merge_verified":"pass","issue_closed":"pass","build_passed":"pass"}}')"#,
        )
        .bind(id)
        .bind(json!({"phase_gate":gate}).to_string())
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO auto_queue_phase_gates (run_id,phase,dispatch_id,final_phase)
             VALUES ('run-1',0,$1,true)",
        )
        .bind(id)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO kv_meta (key,value) VALUES ('reconcile_dispatch:' || $1,$1)")
            .bind(id)
            .execute(&pool)
            .await?;
        assert_eq!(
            consume_native_dispatch_completion_pg(&pool, id).await?,
            CompletionEffect::NativeFinalized
        );
        assert_eq!(run_state(&pool).await, ("completed".to_string(), None));
        assert_eq!(notices(&pool).await.len(), 1);
        assert!(replay_ids(&pool).await?.is_empty());
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn completion_replay_consumes_failed_and_missing_dispatch_markers_pg() -> anyhow::Result<()> {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        "INSERT INTO task_dispatches (id,status) VALUES ('failed','failed');
         INSERT INTO kv_meta (key,value) VALUES ('reconcile_dispatch:failed','failed'),
             ('reconcile_dispatch:missing','missing')",
    )
    .execute(&pool)
    .await?;
    for id in ["failed", "missing"] {
        assert_eq!(
            consume_native_dispatch_completion_pg(&pool, id).await?,
            CompletionEffect::Obsolete
        );
        assert_eq!(
            consume_native_dispatch_completion_pg(&pool, id).await?,
            CompletionEffect::NotClaimed
        );
    }
    assert!(replay_ids(&pool).await?.is_empty());
    pool.close().await;
    db.drop().await;
    Ok(())
}
