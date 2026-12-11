use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{attach_routine, get_routine};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, RoutineExecutionMode, RunnerSpec,
};
use crate::services::routines::store::{NewRoutine, RoutineStore};

fn command_routine() -> NewRoutine {
    NewRoutine {
        agent_id: None,
        fallback_agent_id: None,
        max_retries: None,
        script_ref: None,
        name: "report".into(),
        status: Some("paused".into()),
        execution_strategy: "fresh".into(),
        schedule: None,
        next_due_at: None,
        checkpoint: None,
        discord_thread_id: None,
        timeout_secs: None,
    }
}

async fn get_view(state: &crate::server::routes::AppState, id: &str) -> Value {
    let Json(body) = get_routine(State(state.clone()), Path(id.to_string()))
        .await
        .expect("GET routine");
    body["routine"].clone()
}

#[tokio::test(flavor = "current_thread")]
async fn command_runner_row_stores_null_script_ref_and_returns_its_runner_on_get_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let store =
        RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 4096);
    let runner = RunnerSpec::Command {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "true".into()],
        cwd: "/tmp".into(),
    };
    let definition = ExecutionDefinition {
        mode: RoutineExecutionMode::Script,
        runner,
    };
    let attached = store
        .attach_routine_with_execution(command_routine(), Some(&definition), 3)
        .await
        .expect("command row is storable without a script_ref");
    let stored: Option<String> =
        sqlx::query_scalar("SELECT script_ref FROM routines WHERE id = $1")
            .bind(&attached.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, None);

    let view = get_view(&state, &attached.id).await;
    assert_eq!(view["script_ref"], Value::Null, "{view}");
    assert_eq!(view["execution_mode"], "script");
    assert_eq!(
        view["runner"],
        json!({"kind": "command", "program": "/bin/sh", "args": ["-c", "true"], "cwd": "/tmp"})
    );

    for (id, mode, runner) in [
        ("no-runner", None, None),
        (
            "quickjs-runner",
            Some("thread"),
            Some(r#"{"kind": "quickjs"}"#),
        ),
    ] {
        let error = sqlx::query(
            "INSERT INTO routines (id, script_ref, name, execution_strategy, execution_mode, runner)
             VALUES ($1, NULL, 'x', 'fresh', $2, $3::jsonb)",
        )
        .bind(id)
        .bind(mode)
        .bind(runner)
        .execute(&pool)
        .await
        .expect_err("only a command runner may omit script_ref");
        assert!(
            error
                .to_string()
                .contains("routines_script_ref_runner_check"),
            "{id}: {error}"
        );
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn quickjs_routine_view_bytes_are_unchanged_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, status, execution_strategy, created_at, updated_at)
         VALUES ('golden', 'daily.js', 'daily', 'enabled', 'fresh',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let expected = json!({
        "agent_id": null, "checkpoint": null, "created_at": "2026-01-01T00:00:00Z",
        "discord_thread_id": null, "effective_execution_mode": "thread",
        "effective_provider": null, "execution_compatibility": "legacy_fresh",
        "execution_mode": null, "execution_node": null, "execution_strategy": "fresh",
        "fallback_agent_id": null, "headless_failure_notice_limit": 3, "id": "golden",
        "in_flight_run_id": null, "last_result": null, "last_run_at": null, "max_retries": 0,
        "model": null, "model_source": "inherited", "name": "daily", "next_due_at": null,
        "pause_reason": null, "provider": null, "provider_source": "inherited",
        "runner": {"kind": "quickjs", "script_ref": "daily.js"}, "schedule": null,
        "script_ref": "daily.js", "status": "enabled", "timeout_secs": null,
        "updated_at": "2026-01-01T00:00:00Z",
    });
    assert_eq!(
        serde_json::to_string(&get_view(&state, "golden").await).unwrap(),
        serde_json::to_string(&expected).unwrap()
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn malformed_command_runners_are_refused_with_422_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let cases = [
        (
            json!({"program": "sh", "args": [], "cwd": "/tmp"}),
            "absolute path",
        ),
        (
            json!({"program": "/bin/sh", "args": "-c true", "cwd": "/tmp"}),
            "valid fields",
        ),
        (
            json!({"program": "/bin/sh", "args": [], "cwd": "/no/such/dir"}),
            "existing absolute directory",
        ),
    ];
    for (mut runner, expected) in cases {
        runner["kind"] = json!("command");
        let body = json!({"name": "report", "execution_mode": "script", "runner": runner});
        let refused = attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .expect_err("malformed command runner");
        assert_eq!(
            refused.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{runner}"
        );
        assert!(
            refused.message().contains(expected),
            "{runner}: {}",
            refused.message()
        );
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM routines")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "refused requests must not write");

    pool.close().await;
    db.drop().await;
}
