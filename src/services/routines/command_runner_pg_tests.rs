use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::Value;
use sqlx::PgPool;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, RoutineExecutionMode, RunnerSpec,
};
use crate::services::routines::store::{NewRoutine, RoutineStore};
use crate::services::routines::{RoutineScriptLoader, run_due_tick};

fn store(pool: &PgPool) -> RoutineStore {
    RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 64 * 1024)
}

fn new_routine(name: &str, script_ref: Option<&str>) -> NewRoutine {
    NewRoutine {
        agent_id: None,
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: script_ref.map(str::to_string),
        name: name.into(),
        status: None,
        execution_strategy: "fresh".into(),
        schedule: None,
        next_due_at: Some(Utc::now() - Duration::minutes(1)),
        checkpoint: None,
        discord_thread_id: None,
        timeout_secs: None,
    }
}

async fn attach_command(store: &RoutineStore, name: &str, script: &str, due: bool) -> String {
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Script,
        runner: RunnerSpec::Command {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: "/tmp".into(),
        },
    };
    let mut routine = new_routine(name, None);
    if !due {
        routine.next_due_at = None;
    }
    store
        .attach_routine_with_execution(routine, Some(&definition), 3)
        .await
        .unwrap()
        .id
}

async fn run_row(
    pool: &PgPool,
    run_id: &str,
) -> (String, Option<String>, Option<String>, Option<Value>) {
    sqlx::query_as("SELECT status, action, turn_id, result_json FROM routine_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn command_run_closes_from_its_exit_and_boot_recovery_interrupts_without_respawn_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let loader = RoutineScriptLoader::new().unwrap();
    attach_command(&store, "exit-two", "exit 2", true).await;

    let outcomes = run_due_tick(&store, &loader, &[], None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    let (status, action, turn_id, result) = run_row(&pool, &outcomes[0].run_id).await;
    assert_eq!(
        (status.as_str(), action.as_deref()),
        ("failed", Some("command"))
    );
    assert_eq!(turn_id, None, "a command run starts no provider turn");
    assert_eq!(result.unwrap()["exit_code"], 2);

    let marker = tempfile::tempdir().unwrap();
    let marker_path = marker.path().join("spawned");
    let recovered_id = attach_command(
        &store,
        "recovered",
        &format!("echo spawned > {}", marker_path.display()),
        false,
    )
    .await;
    let claimed = store.claim_run_now(&recovered_id).await.unwrap().unwrap();
    sqlx::query(
        "UPDATE routine_runs SET lease_expires_at = NOW() - INTERVAL '1 minute' WHERE id = $1",
    )
    .bind(&claimed.run_id)
    .execute(&pool)
    .await
    .unwrap();

    let recovered = store.recover_stale_running_runs().await.unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].run_id, claimed.run_id);
    assert_eq!(run_row(&pool, &claimed.run_id).await.0, "interrupted");
    let outcomes = run_due_tick(&store, &loader, &[], None, None, 5, false)
        .await
        .unwrap();
    assert!(
        outcomes
            .iter()
            .all(|outcome| outcome.routine_id != recovered_id),
        "{outcomes:?}"
    );
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM routine_runs WHERE routine_id = $1")
        .bind(&recovered_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 1);
    assert!(
        !marker_path.exists(),
        "the interrupted run is never respawned"
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn script_mode_quickjs_agent_action_fails_as_forbidden_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.js");
    std::fs::write(
        &path,
        r#"agentdesk.routines.register({
             name: "agent",
             tick() { return { action: "agent", prompt: "do it" }; }
           });"#,
    )
    .unwrap();
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &path).unwrap();
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Script,
        runner: RunnerSpec::quickjs("agent.js"),
    };
    store
        .attach_routine_with_execution(new_routine("agent", Some("agent.js")), Some(&definition), 3)
        .await
        .unwrap();

    let outcomes = run_due_tick(&store, &loader, &[], None, None, 1, false)
        .await
        .unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "failed");
    assert_eq!(outcomes[0].error.as_deref(), Some("agent_action_forbidden"));
    let (_, _, turn_id, _) = run_row(&pool, &outcomes[0].run_id).await;
    assert_eq!(turn_id, None);

    pool.close().await;
    db.drop().await;
}
