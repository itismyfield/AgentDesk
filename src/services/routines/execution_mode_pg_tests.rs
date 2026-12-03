//! Execution-mode definitions against PostgreSQL: claim snapshot, legacy provenance and the
//! DB constraints behind the API checks.
use std::sync::Arc;

use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, RoutineExecutionMode, is_definition_constraint_violation,
};
use crate::services::routines::store::{NewRoutine, RoutinePatch, RoutineStore};

fn store(pool: &PgPool) -> RoutineStore {
    RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    )
}

fn routine(script_ref: &str, strategy: &str, thread: Option<&str>) -> NewRoutine {
    NewRoutine {
        agent_id: Some("boot-agent".into()),
        fallback_agent_id: None,
        max_retries: Some(0),
        script_ref: script_ref.into(),
        name: script_ref.trim_end_matches(".js").into(),
        status: None,
        execution_strategy: strategy.into(),
        schedule: None,
        next_due_at: Some(Utc::now() - Duration::minutes(1)),
        checkpoint: None,
        discord_thread_id: thread.map(str::to_string),
        timeout_secs: None,
    }
}

fn thread_definition(script_ref: &str) -> ExecutionDefinition {
    ExecutionDefinition {
        mode: RoutineExecutionMode::Thread,
        runner: json!({"kind": "quickjs", "script_ref": script_ref}),
    }
}

async fn insert_boot_agent(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc)
         VALUES ('boot-agent', 'boot agent', 'claude', '6551001')",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn run_spec(pool: &PgPool, run_id: &str) -> Value {
    sqlx::query_scalar("SELECT run_spec FROM routine_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn definition_constraints_reject_writes_that_race_past_the_api_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let store = store(&pool);
    let explicit = store
        .attach_routine_with_execution(
            routine("explicit.js", "persistent", None),
            Some(&thread_definition("explicit.js")),
            3,
        )
        .await
        .unwrap();
    assert_eq!(explicit.execution_strategy, "fresh");

    let error = store
        .patch_routine(
            &explicit.id,
            RoutinePatch {
                execution_strategy: Some("persistent".into()),
                ..RoutinePatch::default()
            },
        )
        .await
        .expect_err("explicit mode stays fresh");
    assert!(is_definition_constraint_violation(&error), "{error}");
    let error = store
        .patch_routine(
            &explicit.id,
            RoutinePatch {
                headless_failure_notice_limit: Some(0),
                ..RoutinePatch::default()
            },
        )
        .await
        .expect_err("limit below range");
    assert!(is_definition_constraint_violation(&error), "{error}");

    // A client that predates the new columns still gets the null-mode contract and N = 3.
    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, execution_strategy)
         VALUES ('old-client', 'old.js', 'old', 'fresh')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let projection = store
        .load_execution_definitions(&["old-client".to_string()])
        .await
        .unwrap()
        .remove("old-client")
        .expect("old row")
        .projection();
    assert_eq!(
        (
            projection.execution_mode,
            projection.effective_execution_mode,
            projection.execution_compatibility,
            projection.headless_failure_notice_limit,
        ),
        (None, Some("thread"), "legacy_fresh", 3)
    );

    // The runner CHECK must refuse rows whose kind or mode is missing, not let them pass as UNKNOWN.
    let cases = [
        ("{}", None, false),
        (r#"{"kind": null}"#, None, false),
        (r#"{"kind": "command"}"#, None, false),
        (r#"{"kind": "command"}"#, Some("thread"), false),
        (r#"{"kind": "quickjs"}"#, Some("thread"), true),
        (r#"{"kind": "command"}"#, Some("script"), true),
    ];
    for (index, (runner, mode, accepted)) in cases.into_iter().enumerate() {
        let inserted = sqlx::query(
            "INSERT INTO routines (id, script_ref, name, execution_strategy, execution_mode, runner)
             VALUES ($1, 'm.js', 'm', 'fresh', $2, $3::jsonb)",
        )
        .bind(format!("runner-{index}"))
        .bind(mode)
        .bind(runner)
        .execute(&pool)
        .await;
        match inserted {
            Ok(_) => assert!(accepted, "{runner} / {mode:?} must be refused"),
            Err(error) => {
                assert!(!accepted, "{runner} / {mode:?}: {error}");
                assert!(
                    error.to_string().contains("routines_runner_shape_check"),
                    "{error}"
                );
            }
        }
    }

    pool.close().await;
    db.drop().await;
}
