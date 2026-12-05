//! Routine handlers refuse explicit execution modes before any row is written.
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{attach_routine, patch_routine};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::server::routes::api_transport_tests::pg_route_state;

async fn rows(pool: &sqlx::PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(r) FROM routines r ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn explicit_modes_are_refused_with_422_and_leave_routines_untouched_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);

    let (status, Json(created)) = attach_routine(
        State(state.clone()),
        Json(serde_json::from_value(json!({"script_ref": "daily.js"})).unwrap()),
    )
    .await
    .expect("legacy attach");
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["routine"]["execution_mode"], Value::Null);
    assert_eq!(
        created["routine"]["execution_compatibility"],
        "legacy_fresh"
    );
    assert_eq!(created["routine"]["headless_failure_notice_limit"], 3);
    let routine_id = created["routine"]["id"].as_str().unwrap().to_string();
    let before = rows(&pool).await;

    for mode in [
        json!("headless"),
        json!("thread"),
        json!("channel"),
        json!("script"),
    ] {
        let body = json!({"script_ref": "other.js", "execution_mode": mode});
        let refused = attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .expect_err("explicit mode attach");
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{mode}");
    }
    for mode in [
        json!("headless"),
        json!("thread"),
        json!("channel"),
        json!("script"),
        Value::Null,
    ] {
        let body = json!({"name": "renamed", "execution_mode": mode});
        let refused = patch_routine(
            State(state.clone()),
            Path(routine_id.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .expect_err("explicit mode patch");
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{mode}");
    }
    assert_eq!(rows(&pool).await, before, "refused requests must not write");

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn provider_choices_an_agent_cannot_run_are_refused_and_the_view_marks_inherited_values_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx) VALUES ('duo','Duo','claude','7101','7102'), ('solo','Solo','claude','7201',NULL)")
        .execute(&pool).await.unwrap();
    let state = pg_route_state(pool.clone(), None);
    let attach = |body: Value| {
        attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
    };
    for body in [
        json!({"script_ref": "a.js", "fallback_agent_id": "duo", "provider": "codex"}),
        json!({"script_ref": "a.js", "agent_id": "solo", "provider": "codex"}),
        json!({"script_ref": "a.js", "agent_id": "duo", "model": "gpt-x"}),
        json!({"script_ref": "a.js", "agent_id": "duo", "provider": "nope"}),
        json!({"script_ref": "a.js", "agent_id": "duo", "fallback_agent_id": "solo", "provider": "codex"}),
    ] {
        let refused = attach(body.clone()).await.expect_err("unrunnable choice");
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    assert!(
        rows(&pool).await.is_empty(),
        "refused attaches must not write"
    );

    let body =
        json!({"script_ref": "a.js", "agent_id": "duo", "provider": "codex", "model": "gpt-x"});
    let (_, Json(created)) = attach(body).await.expect("runnable choice");
    let routine = &created["routine"];
    assert_eq!(
        (&routine["provider"], &routine["model"]),
        (&json!("codex"), &json!("gpt-x"))
    );
    assert_eq!(routine["provider_source"], "explicit");
    let id = routine["id"].as_str().unwrap().to_string();
    let patch = |body: Value| {
        patch_routine(
            State(state.clone()),
            Path(id.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
    };
    let before = rows(&pool).await;
    for body in [
        json!({"agent_id": "solo"}),
        json!({"provider": null}),
        json!({"agent_id": null}),
    ] {
        let refused = patch(body.clone()).await.expect_err("unrunnable patch");
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    }
    assert_eq!(rows(&pool).await, before, "refused patches must not write");

    let Json(patched) = patch(json!({"provider": null, "model": null, "agent_id": "solo"}))
        .await
        .unwrap();
    let routine = &patched["routine"];
    assert_eq!(
        (&routine["agent_id"], &routine["provider"]),
        (&json!("solo"), &Value::Null)
    );
    assert_eq!(routine["effective_provider"], "claude");
    assert_eq!(
        (&routine["provider_source"], &routine["model_source"]),
        (&json!("inherited"), &json!("inherited"))
    );
    pool.close().await;
    db.drop().await;
}

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, header},
};
use std::{net::SocketAddr, path::Path as FsPath, sync::Arc};
use tower::ServiceExt;

use crate::services::routines::{RoutineScriptLoader, run_due_tick};
use crate::test_support::wait::{WAIT_CAP, await_within};

const CONDITIONAL_AUTH: &str = "conditional-routine-fixture";

fn conditional_router(pool: sqlx::PgPool, dir: &FsPath) -> Router {
    let mut state = pg_route_state(pool, Some(CONDITIONAL_AUTH));
    let config = Arc::make_mut(&mut state.config);
    config.routines.enabled = true;
    config.routines.dir = dir.into();
    config.routines.additional_dirs.clear();
    config.routines.max_consecutive_failures = 0;
    Router::new().nest(
        "/api",
        super::super::domains::ops::router(state.clone()).with_state(state),
    )
}

async fn conditional_request(
    app: &Router,
    method: &str,
    path: &str,
    peer: &str,
    body: &str,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "delivery-A");
    if !path.contains("/hook/") {
        request = request.header(header::AUTHORIZATION, format!("Bearer {CONDITIONAL_AUTH}"));
    }
    let request = request
        .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = await_within(app.clone().oneshot(request), WAIT_CAP)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, 128 * 1024).await.unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_check_drives_actions_with_bounded_output_and_time_pg() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(pool.clone(), root.path());
    let loader = RoutineScriptLoader::new().unwrap();
    let store = super::helpers::routine_store(&pg_route_state(pool.clone(), None)).unwrap();
    for (mode, command, action) in [
        ("change", "printf changed", "agent"),
        ("quiet", "printf quiet; exit 2", "skip"),
        (
            "large",
            "yes x | head -c 90000; yes e | head -c 90000 >&2",
            "complete",
        ),
        ("slow", "exec sleep 60", "complete"),
    ] {
        let entry = format!("{mode}.sh");
        let path = root.path().join(&entry);
        std::fs::write(&path, format!("#!/bin/sh\n{command}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let script = root.path().join(format!("{mode}.js"));
        std::fs::write(
            &script,
            format!(
                r#"
            agentdesk.routines.register({{
                name: "condition", metadata: {{check: {{entrypoint: "{entry}"}}}},
                tick(ctx) {{
                    const t = ctx.trigger;
                    if (!t || t.source !== "check") throw new Error("missing check");
                    if (t.stdout === "changed" && t.exitCode === 0)
                        return {{action: "agent", prompt: t.stdout}};
                    if (t.stdout === "quiet" && t.exitCode === 2)
                        return {{action: "skip", reason: t.stdout}};
                    return {{action: "complete", result: t}};
                }}
            }});
        "#
            ),
        )
        .unwrap();
        loader.load_script(root.path(), &script).unwrap();
        let (status, _, _) = conditional_request(
            &app,
            "POST",
            "/api/routines",
            "127.0.0.1:1",
            &json!({"script_ref":format!("{mode}.js"), "schedule":"@every 3600s", "next_due_at":"2000-01-01T00:00:00Z"})
                .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let start = std::time::Instant::now();
        let roots = [root.path().into()];
        let runs = await_within(
            run_due_tick(&store, &loader, &roots, None, None, 1, false),
            WAIT_CAP,
        )
        .await
        .unwrap();
        assert_eq!(runs[0].action, action, "{mode}: {:?}", runs[0]);
        if mode == "large" {
            let result = runs[0].result_json.as_ref().unwrap();
            assert_eq!(result["status"], "exited");
            assert_eq!(result["stdout"].as_str().unwrap().len(), 4096);
            assert_eq!(result["stderr"].as_str().unwrap().len(), 1024);
            assert_eq!(result["stdoutTruncated"], true);
        }
        if mode == "slow" {
            assert_eq!(runs[0].result_json.as_ref().unwrap()["status"], "timeout");
            assert!(start.elapsed() < WAIT_CAP);
        }
    }
    pool.close().await;
    db.drop().await;
}
