use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use super::{attach_routine, get_routine, patch_routine, resume_routine, run_routine_now};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::routes::AppState;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::routines::execution_mode::{
    ExecutionDefinition, RoutineExecutionMode, RunnerSpec,
};
use crate::services::routines::store::{NewRoutine, RoutineStore};

async fn rows(pool: &sqlx::PgPool) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(r) FROM routines r ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn unavailable_modes_are_refused_and_headless_and_script_are_created_and_claimed_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);

    let (status, _, Json(created)) = attach_routine(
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

    for mode in ["thread", "channel"] {
        let body = json!({"script_ref": "other.js", "execution_mode": mode});
        let refused = attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .expect_err("explicit mode attach");
        assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY, "{mode}");
    }
    for mode in [json!("thread"), json!("channel"), Value::Null] {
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

    let store = crate::services::routines::RoutineStore::new_with_timezone_and_checkpoint_limit(
        std::sync::Arc::new(pool.clone()),
        "UTC",
        4096,
    );
    for body in [
        json!({"script_ref": "headless.js", "execution_mode": "headless"}),
        json!({"name": "report", "execution_mode": "script",
               "runner": {"kind": "command", "program": "/bin/sh", "args": ["-c", "true"], "cwd": "/tmp"}}),
    ] {
        let (status, _, Json(created)) = attach_routine(
            State(state.clone()),
            Json(serde_json::from_value(body.clone()).unwrap()),
        )
        .await
        .expect("available explicit mode");
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = created["routine"]["id"].as_str().unwrap();
        let claimed = store.claim_run_now(id).await.unwrap().expect("claim");
        let mode: Option<String> = sqlx::query_scalar(
            "SELECT run_spec ->> 'execution_mode' FROM routine_runs WHERE id = $1",
        )
        .bind(&claimed.run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(mode, body["execution_mode"].as_str().map(str::to_string));
    }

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
    let (_, _, Json(created)) = attach(body).await.expect("runnable choice");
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

fn conditional_state(pool: sqlx::PgPool, dir: &FsPath) -> AppState {
    let mut state = pg_route_state(pool, None);
    state.cluster_instance_id = Some("routine-instance".into());
    let config = Arc::make_mut(&mut state.config);
    config.routines.enabled = true;
    config.routines.dir = dir.into();
    config.routines.additional_dirs.clear();
    config.routines.max_consecutive_failures = 0;
    state
}

fn conditional_router(state: AppState) -> Router {
    Router::new().nest(
        "/api",
        super::super::domains::ops::router(state.clone()).with_state(state),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn routine_placement_survives_definition_edits_in_run_history_pg() {
    let scripts = tempfile::tempdir().unwrap();
    std::fs::write(
        scripts.path().join("placement.js"),
        "agentdesk.routines.register({name:'placement',tick(){return {action:'complete'};}});",
    )
    .unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = conditional_state(pool.clone(), scripts.path());
    let store = super::helpers::routine_store(&state).unwrap();
    let app = conditional_router(state);
    let peer = "100.64.0.1:1";
    let (status, _, created) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        peer,
        r#"{"script_ref":"placement.js","next_due_at":"2000-01-01T00:00:00Z","execution_node":"worker-label"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["routine"]["execution_node"], "worker-label");

    // A registry fixture supplies observations for the scheduled claim.
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, labels, last_heartbeat_at)
         VALUES ('worker-instance', '[\"worker-label\"]', NOW())",
    )
    .execute(&pool)
    .await
    .unwrap();
    let id = created["routine"]["id"].as_str().unwrap();
    let path = format!("/api/routines/{id}");
    let manual_path = format!("{path}/run-now");
    let claimed = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    assert_eq!(claimed.routine_id, id);

    let (status, _, renamed) =
        conditional_request(&app, "PATCH", &path, peer, r#"{"name":"renamed"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["routine"]["execution_node"], "worker-label");
    let (status, _, updated) = conditional_request(
        &app,
        "PATCH",
        &path,
        peer,
        r#"{"execution_node":"routine-instance"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["routine"]["execution_node"], "routine-instance");
    let (status, _, _) = conditional_request(&app, "POST", &manual_path, peer, "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        store
            .finish_run(&claimed.run_id, None, None, None, None)
            .await
            .unwrap()
    );

    let (status, _, manual) = conditional_request(&app, "POST", &manual_path, peer, "").await;
    assert_eq!(status, StatusCode::OK, "{manual}");
    assert_eq!(manual["outcome"]["status"], "succeeded");
    let (status, _, cleared) =
        conditional_request(&app, "PATCH", &path, peer, r#"{"execution_node":null}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["routine"].get("execution_node"), Some(&Value::Null));
    let (status, _, unassigned) = conditional_request(&app, "POST", &manual_path, peer, "").await;
    assert_eq!(status, StatusCode::OK, "{unassigned}");

    let (_, _, history) = conditional_request(&app, "GET", &format!("{path}/runs"), peer, "").await;
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    let placement = |run_id: &str| {
        &runs.iter().find(|run| run["id"] == run_id).unwrap()["run_spec"]["placement"]
    };
    assert_eq!(
        placement(&claimed.run_id),
        &json!({
            "requested_node": "worker-label",
            "requested_instance_id": "worker-instance",
            "requested_node_status": "online",
            "requested_node_ready": null,
            "execution_instance_id": "routine-instance",
            "execution_node_ready": true,
            "fallback_reason": "placement_inactive",
        })
    );
    assert_eq!(
        placement(manual["outcome"]["run_id"].as_str().unwrap()),
        &json!({
            "requested_node": "routine-instance",
            "requested_instance_id": "routine-instance",
            "requested_node_status": "local",
            "requested_node_ready": true,
            "execution_instance_id": "routine-instance",
            "execution_node_ready": true,
            "fallback_reason": null,
        })
    );
    let unassigned = placement(unassigned["outcome"]["run_id"].as_str().unwrap());
    assert_eq!(unassigned.get("requested_node"), Some(&Value::Null));
    assert_eq!(unassigned.get("fallback_reason"), Some(&Value::Null));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_placement_label_ignores_stale_offline_node_pg() {
    let scripts = tempfile::tempdir().unwrap();
    std::fs::write(
        scripts.path().join("placement.js"),
        "agentdesk.routines.register({name:'placement',tick(){return {action:'complete'};}});",
    )
    .unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), scripts.path()));
    let peer = "100.64.0.1:1";

    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, labels, last_heartbeat_at) VALUES
         ('worker-old', 'offline', '[\"worker-label\"]', NOW() - INTERVAL '1 hour'),
         ('worker-new', 'online', '[\"worker-label\"]', NOW()),
         ('routine-instance-old', 'offline', '[\"local-label\"]', NOW() - INTERVAL '1 hour'),
         ('routine-instance', 'online', '[\"local-label\"]', NOW()),
         ('worker-only-offline', 'offline', '[\"offline-label\"]', NOW() - INTERVAL '1 hour')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let (status, _, created) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        peer,
        r#"{"script_ref":"placement.js","execution_node":"worker-label"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["routine"]["id"].as_str().unwrap();
    let path = format!("/api/routines/{id}");
    let manual_path = format!("{path}/run-now");

    let run_selector = |selector: &str| {
        let app = app.clone();
        let path = path.clone();
        let manual_path = manual_path.clone();
        let body = json!({"execution_node": selector}).to_string();
        async move {
            let (status, _, patched) = conditional_request(&app, "PATCH", &path, peer, &body).await;
            assert_eq!(status, StatusCode::OK, "{patched}");
            let (status, _, manual) =
                conditional_request(&app, "POST", &manual_path, peer, "").await;
            assert_eq!(status, StatusCode::OK, "{manual}");
            (
                patched,
                manual["outcome"]["run_id"].as_str().unwrap().to_owned(),
            )
        }
    };

    let (_, remote_run) = run_selector("worker-label").await;
    let (_, local_run) = run_selector("local-label").await;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, labels, last_heartbeat_at)
         VALUES ('worker-peer', 'online', '[\"worker-label\"]', NOW())",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (_, ambiguous_run) = run_selector("worker-label").await;
    let (_, offline_run) = run_selector("offline-label").await;
    let (_, missing_run) = run_selector("no-such-node").await;
    let (blank_patch, blank_run) = run_selector("   ").await;
    assert_eq!(
        blank_patch["routine"].get("execution_node"),
        Some(&Value::Null)
    );

    let (_, _, history) = conditional_request(&app, "GET", &format!("{path}/runs"), peer, "").await;
    let runs = history["runs"].as_array().unwrap();
    let placement = |run_id: &str| {
        &runs.iter().find(|run| run["id"] == run_id).unwrap()["run_spec"]["placement"]
    };
    let expect = |node: Option<&str>,
                  instance: Option<&str>,
                  status: Option<&str>,
                  ready: Option<bool>,
                  fallback: Option<&str>| {
        json!({
            "requested_node": node,
            "requested_instance_id": instance,
            "requested_node_status": status,
            "requested_node_ready": ready,
            "execution_instance_id": "routine-instance",
            "execution_node_ready": true,
            "fallback_reason": fallback,
        })
    };
    for (run_id, expected) in [
        (
            &remote_run,
            expect(
                Some("worker-label"),
                Some("worker-new"),
                Some("online"),
                None,
                Some("placement_inactive"),
            ),
        ),
        (
            &local_run,
            expect(
                Some("local-label"),
                Some("routine-instance"),
                Some("local"),
                Some(true),
                None,
            ),
        ),
        (
            &ambiguous_run,
            expect(
                Some("worker-label"),
                None,
                Some("ambiguous"),
                None,
                Some("placement_inactive"),
            ),
        ),
        (
            &offline_run,
            expect(
                Some("offline-label"),
                Some("worker-only-offline"),
                Some("offline"),
                None,
                Some("placement_inactive"),
            ),
        ),
        (
            &missing_run,
            expect(
                Some("no-such-node"),
                None,
                Some("missing"),
                None,
                Some("placement_inactive"),
            ),
        ),
        (&blank_run, expect(None, None, None, None, None)),
    ] {
        assert_eq!(placement(run_id), &expected, "{run_id}");
    }

    pool.close().await;
    db.drop().await;
}

async fn conditional_request(
    app: &Router,
    method: &str,
    path: &str,
    peer: &str,
    body: &str,
) -> (StatusCode, HeaderMap, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Idempotency-Key", "delivery-A")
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
    let app = conditional_router(conditional_state(pool.clone(), root.path()));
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
        ("slow", "exec sleep 60", "skip"),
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
            assert_eq!(
                runs[0].result_json.as_ref().unwrap()["check"]["status"],
                "timeout"
            );
            assert!(start.elapsed() < WAIT_CAP);
        }
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_quiet_until_pg() {
    check_window_settlement(false).await;
    check_window_settlement(true).await;
}

#[cfg(unix)]
async fn check_window_settlement(empty_response: bool) {
    use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
    use crate::services::discord::{health, runtime_store};
    use crate::services::routines::agent_executor::{
        owner_hook_tests::{OWNER, ReservedStart, STARTS},
        test_access::bind_observer,
    };
    use crate::services::routines::{CHECK_NOW, poll_agent_turns};
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use poise::serenity_prelude::ChannelId;
    use std::{cell::RefCell, os::unix::fs::PermissionsExt};

    let root = crate::config::TestRuntimeRootGuard::new();
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    health::runtime_registry::install_owner_actor();
    let channel = ChannelId::new(78595002 + u64::from(empty_response));
    let owner = ChannelMailboxRegistry::default().handle(channel);
    owner
        .v2_adopt(
            runtime_store::discord_pending_queue_root()
                .unwrap()
                .join("quiet-owner.json"),
            "conditional-quiet".into(),
        )
        .await
        .unwrap();

    let check = root.path().join("check.sh");
    std::fs::write(
        &check,
        "#!/bin/sh\nprintf 'check\\n' >> calls\nprintf alert-A\n",
    )
    .unwrap();
    std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o700)).unwrap();
    let calls =
        || std::fs::read_to_string(root.path().join("calls")).map_or(0, |log| log.lines().count());
    std::fs::write(root.path().join("quiet.js"), r#"
        agentdesk.routines.register({
            name: "quiet", metadata: {check: {entrypoint: "check.sh",
                window: {days: ["Mon", "Tue"], start: "09:00", end: "17:00"},
                oncePerWindow: true}},
            tick(ctx) {
                if (ctx.trigger?.exitCode !== 0) throw new Error("check failed");
                const seen = ctx.trigger.stdout;
                if (seen === ctx.checkpoint?.seen) return {action: "skip", reason: "same_detection"};
                return {action: "agent", prompt: seen, checkpoint: {seen}};
            }
        });
    "#).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id, name, provider, discord_channel_cc) VALUES ('quiet-agent', 'Quiet', 'claude', $1)")
        .bind(channel.to_string()).execute(&pool).await.unwrap();
    let state = || conditional_state(pool.clone(), root.path());
    let executor = super::helpers::routine_agent_executor(&state()).unwrap();
    let store = super::helpers::routine_store(&state()).unwrap();
    let app = conditional_router(state());
    let peer = "100.64.0.1:1";
    let (status, _, created) = conditional_request(
        &app, "POST", "/api/routines", peer,
        r#"{"script_ref":"quiet.js","agent_id":"quiet-agent","execution_strategy":"persistent","schedule":"@every 3600s","next_due_at":"2000-01-01T00:00:00Z"}"#,
    ).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let path = format!(
        "/api/routines/{}",
        created["routine"]["id"].as_str().unwrap()
    );
    let manual = format!("{path}/run-now");
    let monday = "2025-01-06T00:00:00Z";
    let run_now = |now: &str| {
        CHECK_NOW.scope(
            now.parse().unwrap(),
            conditional_request(&app, "POST", &manual, peer, ""),
        )
    };
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_dir(root.path()).unwrap();
    let roots = [root.path().into()];
    let runs = CHECK_NOW
        .scope(
            "2025-01-05T00:00:00Z".parse().unwrap(),
            run_due_tick(&store, &loader, &roots, None, None, 1, false),
        )
        .await
        .unwrap();
    assert_eq!(
        calls(),
        0,
        "Sunday in KST must never start the check process"
    );
    assert_eq!(runs[0].status, "skipped");

    let turn = health::reserve_headless_agent_turn(channel)
        .turn_id()
        .to_string();
    let (status, _, fired) = OWNER
        .scope(
            owner.clone(),
            STARTS.scope(
                RefCell::new(
                    [Some(ReservedStart {
                        turn_id: turn.clone(),
                        channel: channel.get(),
                    })]
                    .into(),
                ),
                run_now(monday),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{fired}");
    assert_eq!(fired["outcome"]["action"], "agent");
    assert_eq!(fired["outcome"]["status"], "running");
    assert_eq!(calls(), 1);
    let running = store.list_running_agent_runs(10).await.unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].turn_id.as_deref(), Some(turn.as_str()));
    owner.v2_arm_head_for_tests("quiet-attempt").await.unwrap();
    assert!(
        bind_observer(&store, &running[0], &owner, "quiet-attempt", None)
            .await
            .unwrap()
    );
    if empty_response {
        sqlx::query(
            "INSERT INTO agent_quality_event (source_event_id, correlation_id, event_type, payload)
                     VALUES ($1, $1, 'turn_error', $2)",
        )
        .bind(&turn)
        .bind(json!({"details": {"outcome": "empty_response"}}))
        .execute(&pool)
        .await
        .unwrap();
    } else {
        assert!(
            persist_turn_db(
                Some(&pool),
                PersistSessionTranscript {
                    turn_id: &turn,
                    session_key: None,
                    channel_id: None,
                    agent_id: Some("quiet-agent"),
                    provider: Some("claude"),
                    dispatch_id: None,
                    user_message: "alert-A",
                    assistant_message: "Alert handled",
                    events: &[],
                    duration_ms: None,
                    turn_started_at_millis: None,
                }
            )
            .await
            .unwrap()
        );
    }
    let settled = OWNER
        .scope(owner, poll_agent_turns(&store, &executor, 10, false))
        .await
        .unwrap();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].status, "succeeded");

    let (status, _, quiet) = run_now("2025-01-06T07:59:59Z").await;
    assert_eq!(status, StatusCode::OK, "{quiet}");
    let (same_window_reason, same_window_calls, saved_end) = if empty_response {
        ("same_detection", 2, Value::Null)
    } else {
        ("quiet_until", 1, json!("2025-01-06T08:00:00Z"))
    };
    assert_eq!(
        quiet["outcome"]["result_json"]["reason"],
        same_window_reason
    );
    assert_eq!(calls(), same_window_calls);

    let reopened = conditional_router(state());
    let (_, _, reloaded) = conditional_request(&reopened, "GET", &path, peer, "").await;
    let checkpoint = &reloaded["routine"]["checkpoint"];
    assert_eq!(checkpoint["seen"], "alert-A");
    assert_eq!(checkpoint["$adk"]["quiet_until"], saved_end);
    let after_reload = same_window_calls + usize::from(empty_response);
    for (now, reason, count) in [
        ("2025-01-06T07:59:59Z", same_window_reason, after_reload),
        ("2025-01-06T08:00:00Z", "check_window_closed", after_reload),
        ("2025-01-07T00:00:00Z", "same_detection", after_reload + 1),
    ] {
        let (status, _, result) = CHECK_NOW
            .scope(
                now.parse().unwrap(),
                conditional_request(&reopened, "POST", &manual, peer, ""),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["outcome"]["result_json"]["reason"], reason);
        assert_eq!(calls(), count, "{now}");
    }
    let (_, _, history) =
        conditional_request(&reopened, "GET", &format!("{path}/runs"), peer, "").await;
    assert_eq!(
        history["runs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|run| run["turn_id"].is_string())
            .count(),
        1
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn conditional_routine_hook_replays_once_and_leaves_the_due_check_available_pg() {
    use crate::services::discord::{health, runtime_store};
    use crate::services::routines::agent_executor::owner_hook_tests::{
        OWNER, ReservedStart, STARTS,
    };
    use crate::services::routines::store::NextDueAtUpdate;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use poise::serenity_prelude::ChannelId;
    use std::cell::RefCell;

    let root = crate::config::TestRuntimeRootGuard::new();
    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    health::runtime_registry::install_owner_actor();
    let channel = ChannelId::new(78595001);
    let owner = ChannelMailboxRegistry::default().handle(channel);
    owner
        .v2_adopt(
            runtime_store::discord_pending_queue_root()
                .unwrap()
                .join("conditional-owner.json"),
            "conditional-hook".into(),
        )
        .await
        .unwrap();
    let turn = health::reserve_headless_agent_turn(channel)
        .turn_id()
        .to_string();
    std::fs::write(root.path().join("event.js"), r#"
        agentdesk.routines.register({
            name: "event", metadata: {hook: true, check: {entrypoint: "missing.sh"}},
            tick(ctx) {
                if (ctx.trigger?.source === "hook" && ctx.trigger.deliveryId === "delivery-A"
                    && ctx.trigger.body.value === 42 && !ctx.checkpoint?.$adk)
                    return {action:"agent", prompt:"received", checkpoint:{$adk:"ignored", accepted:true},
                            nextDueAt:"2100-01-01T00:00:00Z"};
                throw new Error("unexpected trigger");
            }
        });
    "#).unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id, name, provider, discord_channel_cc) VALUES ('hook-agent', 'Hook', 'claude', '78595001')")
        .execute(&pool).await.unwrap();
    let app = conditional_router(conditional_state(pool.clone(), root.path()));
    let (status, headers, attached) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        &json!({"script_ref":"event.js", "hook":true, "schedule":"@every 3600s", "execution_node":"routine-instance",
                "agent_id":"hook-agent", "execution_strategy":"persistent", "next_due_at":"2000-01-01T00:00:00Z", "checkpoint":{"$adk":"ignored"}})
        .to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let hook = attached["hook"]["path"].as_str().expect("hook path");
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(attached["routine"]["execution_node"], "routine-instance");
    let id = attached["routine"]["id"].as_str().unwrap();
    let due_at = &attached["routine"]["next_due_at"];
    let send = || conditional_request(&app, "POST", hook, "100.64.0.1:1", r#"{"value":42}"#);
    let starts = RefCell::new(
        [Some(ReservedStart {
            turn_id: turn.clone(),
            channel: channel.get(),
        })]
        .into(),
    );
    let ((status_a, _, a), (status_b, _, b)) = OWNER
        .scope(
            owner,
            STARTS.scope(starts, async { tokio::join!(send(), send()) }),
        )
        .await;
    assert_eq!((status_a, status_b), (StatusCode::OK, StatusCode::OK));
    let (first, duplicate) = if a["run_id"].is_null() {
        (b, a)
    } else {
        (a, b)
    };
    assert_eq!(first["action"], "agent");
    let run_id = first["run_id"].as_str().unwrap();
    assert_eq!(
        duplicate,
        json!({"action":"skip", "reason":"duplicate_delivery", "run_id":null})
    );

    let routine_path = format!("/api/routines/{id}");
    let store = super::helpers::routine_store(&pg_route_state(pool.clone(), None)).unwrap();
    let running = store.list_running_agent_runs(10).await.unwrap();
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].turn_id.as_deref(), Some(turn.as_str()));
    let result = running[0].result_json.as_ref().unwrap();
    let next = serde_json::from_value(result["next_due_at"].clone()).unwrap();
    assert!(
        store
            .complete_agent_run(
                run_id,
                None,
                Some(result["checkpoint"].clone()),
                None,
                NextDueAtUpdate::Set(next)
            )
            .await
            .unwrap()
    );

    let (_, _, routine) = conditional_request(&app, "GET", &routine_path, "100.64.0.1:1", "").await;
    assert_eq!(&routine["routine"]["next_due_at"], due_at);
    assert_eq!(routine["routine"]["checkpoint"], json!({"accepted":true}));
    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_dir(root.path()).unwrap();
    let runs = run_due_tick(&store, &loader, &[root.path().into()], None, None, 1, false)
        .await
        .unwrap();
    let result = runs[0].result_json.as_ref().unwrap();
    assert_eq!(result["reason"], "check_failed");
    assert_eq!(result["check"]["error"], "entrypoint_invalid");
    let (status, _, updated) = conditional_request(
        &app,
        "PATCH",
        &routine_path,
        "100.64.0.1:1",
        r#"{"execution_node":"another-instance"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["routine"]["execution_node"], "another-instance");
    assert_eq!(send().await.2, duplicate);
    let (_, _, history) = conditional_request(
        &app,
        "GET",
        &format!("{routine_path}/runs"),
        "100.64.0.1:1",
        "",
    )
    .await;
    let runs = history["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    let hook_run = runs.iter().find(|run| run["id"] == run_id).unwrap();
    assert_eq!(hook_run["run_spec"]["source"], "hook");
    let placement = &hook_run["run_spec"]["placement"];
    assert_eq!(placement["requested_node"], "routine-instance");
    assert_eq!(placement["execution_instance_id"], "routine-instance");
    assert_eq!(placement.get("execution_node_ready"), Some(&Value::Null));
    let started = hook_run["discord_log_sections"]["started"]
        .as_str()
        .unwrap();
    assert!(
        started.lines().any(|line| line == "entry_path: hook"),
        "{started}"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn conditional_routine_hook_refuses_unauthorized_requests_with_uniform_not_found_pg() {
    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let app = conditional_router(conditional_state(pool.clone(), root.path()));
    let (_, _, attached) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        r#"{"script_ref":"event.js","hook":true}"#,
    )
    .await;
    let id = attached["routine"]["id"].as_str().unwrap();
    let hook = attached["hook"]["path"].as_str().expect("hook path");
    let (_, token) = hook.rsplit_once('/').unwrap();
    let missing = format!("/api/routines/missing/hook/{token}");
    for path in [format!("/api/routines/{id}/hook/wrong"), missing] {
        let (status, _, result) =
            conditional_request(&app, "POST", &path, "100.64.0.1:1", "{}").await;
        assert_eq!(
            (status, result),
            (StatusCode::NOT_FOUND, json!({"error":"not found"}))
        );
    }
    let (status, _, _) = conditional_request(&app, "POST", hook, "192.0.2.1:1", "{}").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) =
        conditional_request(&app, "POST", hook, "100.64.0.1:1", &"x".repeat(65537)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let (_, _, plain) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        r#"{"script_ref":"event.js","checkpoint":{"$adk":"ignored"}}"#,
    )
    .await;
    assert_eq!(plain["routine"]["checkpoint"], json!({}));
    let path = format!("/api/routines/{}", plain["routine"]["id"].as_str().unwrap());
    let (_, _, updated) = conditional_request(
        &app,
        "PATCH",
        &path,
        "100.64.0.1:1",
        r#"{"checkpoint":{"$adk":"ignored","count":1}}"#,
    )
    .await;
    assert_eq!(updated["routine"]["checkpoint"], json!({"count":1}));
    pool.close().await;
    db.drop().await;
}

async fn control(state: &AppState, name: &str, id: &str) -> (StatusCode, Value) {
    use super::{
        delete_routine, detach_routine, kill_routine_session, pause_routine, reset_routine_session,
        resume_routine,
    };
    let (s, p) = (State(state.clone()), Path(id.to_string()));
    let ok = |Json(body)| (StatusCode::OK, Json(body));
    let result = match name {
        "pause" => pause_routine(s, p).await.map(ok),
        "resume" => resume_routine(s, p, Json(Default::default())).await.map(ok),
        "resume_at" => {
            let due = json!({"next_due_at": "2999-01-01T00:00:00Z"});
            let body = Json(serde_json::from_value(due).unwrap());
            resume_routine(s, p, body).await.map(ok)
        }
        "detach" => detach_routine(s, p).await.map(ok),
        "delete" => delete_routine(s, p, axum::http::HeaderMap::new(), None).await,
        "reset" => reset_routine_session(s, p).await.map(ok),
        "kill" => kill_routine_session(s, p).await.map(ok),
        _ => unreachable!("{name}"),
    };
    let (status, Json(body)) = result.unwrap_or_else(|error| error.into_json_response());
    (status, body)
}

#[tokio::test(flavor = "current_thread")]
async fn routine_controls_answer_missing_conflict_success_and_missing_pool_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    let (_, _, Json(created)) = attach_routine(
        State(state.clone()),
        Json(serde_json::from_value(json!({"script_ref": "daily.js"})).unwrap()),
    )
    .await
    .expect("attach");
    let id = created["routine"]["id"].as_str().unwrap().to_string();
    let rid = id.as_str();

    let missing = "missing-routine";
    let session = "routine {t} requires execution_strategy=persistent for session control";
    let detached = "routine {t} must be detached before delete; current status is enabled";
    for (name, target, status, error) in [
        ("pause", missing, 404, "enabled routine {t} not found"),
        ("resume", missing, 404, "paused routine {t} not found"),
        (
            "detach",
            missing,
            409,
            "routine {t} is missing, already detached, or currently running",
        ),
        ("delete", missing, 404, "routine {t} not found"),
        ("reset", missing, 404, "routine {t} not found"),
        ("kill", missing, 404, "routine {t} not found"),
        ("reset", rid, 409, session),
        ("kill", rid, 409, session),
        ("delete", rid, 409, detached),
        ("pause", rid, 200, ""),
        ("pause", rid, 200, ""),
        (
            "resume",
            rid,
            409,
            "next_due_at required to resume schedule-less routine",
        ),
        ("resume_at", rid, 200, ""),
        ("detach", rid, 200, ""),
        ("delete", rid, 200, ""),
    ] {
        let (actual, body) = control(&state, name, target).await;
        assert_eq!(actual.as_u16(), status, "{name} {target}: {body}");
        let expected = match status {
            200 => json!({"ok": true, "routine_id": target}),
            _ => json!({
                "code": if status == 404 { "not_found" } else { "conflict" },
                "error": error.replace("{t}", target),
            }),
        };
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&body[key], value, "{name} {target}: {body}");
        }
    }

    let mut no_pool = state.clone();
    no_pool.pg_pool = None;
    for name in ["pause", "resume", "detach", "delete", "reset", "kill"] {
        let (status, body) = control(&no_pool, name, &id).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{name}: {body}");
        assert_eq!(body["code"], "database", "{name}: {body}");
    }
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
async fn conditional_k2_fixture(
    root: &FsPath,
    metadata: Value,
    pool: &sqlx::PgPool,
) -> (Router, String) {
    use std::os::unix::fs::PermissionsExt;

    let check = root.join("check-k2.sh");
    std::fs::write(
        &check,
        "#!/bin/sh\nprintf 'check\\n' >> calls-k2\nif [ -f fail-k2 ]; then exit 1; fi\ncat detection-k2\n",
    )
    .unwrap();
    std::fs::set_permissions(check, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("detection-k2"), "event A").unwrap();
    std::fs::write(
        root.join("condition-k2.js"),
        format!(
            r#"agentdesk.routines.register({{
                name: "condition", metadata: {metadata},
                tick(ctx) {{
                    if (ctx.checkpoint?.$adk) throw new Error("engine checkpoint leaked");
                    return {{action: "agent", prompt: ctx.trigger?.stdout || "fallback",
                             checkpoint: {{seen: ctx.trigger?.stdout}}}};
                }}
            }});"#
        ),
    )
    .unwrap();
    sqlx::query("INSERT INTO agents(id, name, provider, discord_channel_cc) VALUES ('k2-agent', 'K2', 'claude', '78595003')")
        .execute(pool).await.unwrap();
    let mut state = conditional_state(pool.clone(), root);
    Arc::make_mut(&mut state.config)
        .routines
        .max_consecutive_failures = 1;
    let app = conditional_router(state);
    let (status, _, body) = conditional_request(
        &app,
        "POST",
        "/api/routines",
        "100.64.0.1:1",
        r#"{"script_ref":"condition-k2.js","agent_id":"k2-agent","execution_node":"routine-instance","execution_strategy":"persistent","schedule":"@every 3600s"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["routine"]["id"].as_str().unwrap();
    (app, format!("/api/routines/{id}"))
}

#[cfg(unix)]
async fn k2_run(app: &Router, path: &str) -> (StatusCode, Value) {
    let (status, _, body) =
        conditional_request(app, "POST", &format!("{path}/run-now"), "100.64.0.1:1", "").await;
    (status, body)
}

#[cfg(unix)]
async fn k2_get(app: &Router, path: &str) -> Value {
    let (status, _, body) = conditional_request(app, "GET", path, "100.64.0.1:1", "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[cfg(unix)]
async fn k2_start(
    app: &Router,
    path: &str,
    pool: &sqlx::PgPool,
    interrupt: bool,
) -> (
    crate::services::turn_orchestrator::ChannelMailboxHandle,
    crate::services::routines::store::RunningAgentRoutineRun,
) {
    use crate::services::discord::{health, runtime_store};
    use crate::services::routines::agent_executor::owner_hook_tests::{
        OWNER, ReservedStart, STARTS,
    };
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    use poise::serenity_prelude::ChannelId;
    use runtime_store::durable_probe::{Plan, Step, Watch};
    use std::cell::RefCell;

    let generation = runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "5").unwrap();
    health::runtime_registry::install_owner_actor();
    let channel = ChannelId::new(78595003);
    let owner = ChannelMailboxRegistry::default().handle(channel);
    let queue = runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("k2-owner.json");
    owner
        .v2_adopt(queue.clone(), "conditional-k2".into())
        .await
        .unwrap();
    let _fault = interrupt.then(|| {
        Watch::new(
            &queue,
            Plan {
                fail: vec![Step::Write],
                ..Default::default()
            },
        )
    });
    let turn_id = health::reserve_headless_agent_turn(channel)
        .turn_id()
        .to_string();
    let (status, body) = OWNER
        .scope(
            owner.clone(),
            STARTS.scope(
                RefCell::new(
                    [Some(ReservedStart {
                        turn_id: turn_id.clone(),
                        channel: channel.get(),
                    })]
                    .into(),
                ),
                k2_run(app, path),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"]["status"], "running", "{body}");
    let store = super::helpers::routine_store(&pg_route_state(pool.clone(), None)).unwrap();
    let runs = store.list_running_agent_runs(10).await.unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].turn_id.as_deref(), Some(turn_id.as_str()));
    (owner, runs.into_iter().next().unwrap())
}

#[cfg(unix)]
async fn k2_fire(app: &Router, path: &str, pool: &sqlx::PgPool) {
    use crate::services::routines::agent_executor::owner_hook_tests::OWNER;
    let (owner, run) = k2_start(app, path, pool, false).await;
    let state = pg_route_state(pool.clone(), None);
    let store = super::helpers::routine_store(&state).unwrap();
    let executor = super::helpers::routine_agent_executor(&state).unwrap();
    owner.v2_arm_head_for_tests("k2-attempt").await.unwrap();
    sqlx::query("INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'done')")
        .bind(run.turn_id.as_deref().unwrap())
        .execute(pool)
        .await
        .unwrap();
    let poll = || OWNER.scope(owner.clone(), executor.poll_agent_runs(&store, 10, false));
    assert!(poll().await.unwrap().is_empty());
    let outcomes = poll().await.unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "succeeded");
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_k2_dedupes_detection_hash_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (app, path) = conditional_k2_fixture(
        root.path(),
        json!({"check":{"entrypoint":"check-k2.sh"}}),
        &pool,
    )
    .await;
    k2_fire(&app, &path, &pool).await;
    let (status, _, _) = conditional_request(
        &app,
        "PATCH",
        &path,
        "100.64.0.1:1",
        r#"{"checkpoint":null}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let reopened = conditional_router(conditional_state(pool.clone(), root.path()));
    let (_, result) = k2_run(&reopened, &path).await;
    assert_eq!(
        result["outcome"]["result_json"]["reason"], "duplicate_detection",
        "{result}"
    );
    let definition = k2_get(&reopened, &path).await;
    let hashes = definition["routine"]["checkpoint"]["$adk"]["detection_hashes"]
        .as_array()
        .unwrap();
    assert_eq!(hashes.len(), 1);
    assert_eq!(hashes[0].as_str().unwrap().len(), 64);
    let history = k2_get(&reopened, &format!("{path}/runs")).await;
    assert_eq!(
        history["runs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|run| run["turn_id"].is_string())
            .count(),
        1
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_k2_gate_no_records_probability_pg() {
    use crate::services::decision_gate::DecisionGate;

    const PROBE: &str = "ADK_CONDITIONAL_GATE_TEST_CHILD";
    if std::env::var_os(PROBE).is_none() {
        let test = format!(
            "{}::conditional_routine_k2_gate_no_records_probability_pg",
            module_path!()
        )
        .split_once("::")
        .unwrap()
        .1
        .to_string();
        let output = tokio::process::Command::new(std::env::current_exe().unwrap())
            .env(PROBE, "1")
            .args([test.as_str(), "--exact", "--nocapture"])
            .output()
            .await
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1beta/decisions", listener.local_addr().unwrap());
    let upstream = tokio::spawn(
        axum::serve(
            listener,
            Router::new().route(
                "/v1beta/decisions",
                axum::routing::post(|Json(request): Json<Value>| async move {
                    assert_eq!(request["questions"]["q"]["type"], "noul");
                    assert_eq!(
                        request["questions"]["q"]["instructions"],
                        "Is this an incident?"
                    );
                    assert!(
                        request["input"][0]["text"]
                            .as_str()
                            .unwrap()
                            .contains("event A")
                    );
                    Json(json!({"answers":{"q":{"type":"noul","noul":0.25,"confidence":0.9}}}))
                }),
            ),
        )
        .into_future(),
    );
    assert!(
        DecisionGate::for_test(Default::default(), [Some("fixture-only"), None], endpoint,)
            .install_for_test()
    );

    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (app, path) = conditional_k2_fixture(
        root.path(),
        json!({
            "check":{"entrypoint":"check-k2.sh"}, "gate":{"question":"Is this an incident?"}
        }),
        &pool,
    )
    .await;
    let (status, outcome) = k2_run(&app, &path).await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["outcome"]["status"], "skipped", "{outcome}");
    let history = k2_get(&app, &format!("{path}/runs")).await;
    let run = &history["runs"][0];
    assert!(run["turn_id"].is_null());
    assert_eq!(
        run["result_json"],
        json!({"reason":"gate_no", "gate":{
            "answer":false, "confidence":0.9, "probabilities":{"false":0.75,"true":0.25}
        }})
    );
    upstream.abort();
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_k2_once_ends_after_first_turn_pg() {
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (app, path) = conditional_k2_fixture(
        root.path(),
        json!({"check":{"entrypoint":"check-k2.sh"}, "once":true}),
        &pool,
    )
    .await;
    use crate::services::routines::agent_executor::owner_hook_tests::OWNER;
    let (owner, rejected) = k2_start(&app, &path, &pool, false).await;
    let result = rejected.result_json.unwrap();
    assert_eq!(result["status"], "accepted");
    let claim = owner
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("owner")?;
            let front = owner.front().ok_or("front")?;
            owner.grant_front(&front)?;
            owner
                .claim_turn(front.1.message_id, &front)
                .ok_or("claim")?;
            Ok((front, owner.claim_number()))
        })
        .await
        .unwrap();
    owner
        .reject_queued_routine(
            claim,
            result["owner_input"]["context"].clone(),
            "start_rejected: endpoint not local".into(),
        )
        .await
        .unwrap();
    let state = pg_route_state(pool.clone(), None);
    let store = super::helpers::routine_store(&state).unwrap();
    let executor = super::helpers::routine_agent_executor(&state).unwrap();
    OWNER
        .scope(owner, executor.poll_agent_runs(&store, 10, false))
        .await
        .unwrap();
    assert!(store.list_running_agent_runs(1).await.unwrap().is_empty());
    let first = k2_get(&app, &path).await;
    assert_eq!(first["routine"]["status"], "enabled");
    assert!(first["routine"]["checkpoint"]["$adk"]["detection_hashes"].is_null());
    k2_fire(&app, &path, &pool).await;
    let definition = k2_get(&app, &path).await;
    assert_eq!(definition["routine"]["status"], "paused");
    assert_eq!(definition["routine"]["pause_reason"], "once_completed");
    assert_eq!(
        definition["routine"]["checkpoint"]["$adk"]["detection_hashes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    std::fs::write(root.path().join("detection-k2"), "event B").unwrap();
    assert_eq!(k2_run(&app, &path).await.0, StatusCode::CONFLICT);
    assert_eq!(
        std::fs::read_to_string(root.path().join("calls-k2"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_k2_expires_at_boundary_without_opening_turn_pg() {
    let root = tempfile::tempdir().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let expires = "2026-01-01T00:00:00Z";
    let (app, path) = conditional_k2_fixture(
        root.path(),
        json!({
            "check":{"entrypoint":"check-k2.sh"}, "expiresAt":expires
        }),
        &pool,
    )
    .await;
    let (status, result) = crate::services::routines::CHECK_NOW
        .scope(expires.parse().unwrap(), k2_run(&app, &path))
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        result["outcome"]["result_json"]["reason"], "expired",
        "{result}"
    );
    assert!(!root.path().join("calls-k2").exists());
    let history = k2_get(&app, &format!("{path}/runs")).await;
    assert!(history["runs"][0]["turn_id"].is_null());
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_k2_expired_intent_cannot_be_readmitted_pg() {
    use crate::services::routines::{CHECK_NOW, agent_executor::owner_hook_tests::OWNER};
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let expires = chrono::Utc::now() + chrono::Duration::seconds(30);
    let (app, path) = conditional_k2_fixture(
        root.path(),
        json!({
            "check":{"entrypoint":"check-k2.sh"}, "expiresAt":expires, "once":true
        }),
        &pool,
    )
    .await;
    let (owner, pending) = k2_start(&app, &path, &pool, true).await;
    let intent = pending.result_json.unwrap();
    assert_eq!(intent["status"], "input_pending");
    let message = intent["owner_input"]["original"]["message_id"]
        .as_u64()
        .unwrap();
    assert!(!owner.v2_holds_source(message).await.unwrap());
    let state = pg_route_state(pool.clone(), None);
    let store = super::helpers::routine_store(&state).unwrap();
    let executor = super::helpers::routine_agent_executor(&state).unwrap();
    let closed = CHECK_NOW
        .scope(
            expires,
            OWNER.scope(owner.clone(), executor.poll_agent_runs(&store, 10, false)),
        )
        .await
        .unwrap();
    assert!(!owner.v2_holds_source(message).await.unwrap());
    assert_eq!(closed.len(), 1);
    assert_eq!(
        closed[0].result_json.as_ref().unwrap()["status"],
        "channel_input_unavailable"
    );
    assert!(store.list_running_agent_runs(1).await.unwrap().is_empty());
    assert_eq!(k2_get(&app, &path).await["routine"]["status"], "enabled");
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn conditional_routine_k2_check_retries_are_capped_without_user_warnings_pg() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("fail-k2"), "").unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (app, path) = conditional_k2_fixture(
        root.path(),
        json!({"check":{"entrypoint":"check-k2.sh"}}),
        &pool,
    )
    .await;
    let notice_count = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM message_outbox WHERE source = 'routine-runtime'",
        )
        .fetch_one(&pool)
    };
    let notices_at_attach = notice_count().await.unwrap();
    for (attempt, reason) in [
        (1, "check_failed"),
        (2, "check_failed"),
        (3, "check_failed"),
        (3, "check_failure_cap"),
    ] {
        let (status, result) = k2_run(&app, &path).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["outcome"]["status"], "skipped", "{result}");
        assert_eq!(
            result["outcome"]["result_json"]["reason"], reason,
            "{result}"
        );
        assert_eq!(
            result["outcome"]["result_json"]["checkFailures"], attempt,
            "{result}"
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("calls-k2"))
                .unwrap()
                .lines()
                .count(),
            attempt
        );
    }
    let history = k2_get(&app, &format!("{path}/runs")).await;
    assert!(
        history["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["turn_id"].is_null())
    );
    assert_eq!(notice_count().await.unwrap(), notices_at_attach);
    pool.close().await;
    db.drop().await;
}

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

async fn get_view(state: &AppState, id: &str) -> Value {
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

    let Json(_) = resume_routine(
        State(state.clone()),
        Path(attached.id.clone()),
        Json(serde_json::from_value(json!({"next_due_at": "2030-01-01T00:00:00Z"})).unwrap()),
    )
    .await
    .expect("a runnable command runner resumes");
    assert_eq!(get_view(&state, &attached.id).await["status"], "enabled");

    let Json(patched) = patch_routine(
        State(state.clone()),
        Path(attached.id.clone()),
        Json(serde_json::from_value(json!({"execution_mode": "script"})).unwrap()),
    )
    .await
    .expect("an omitted runner keeps the stored command runner");
    assert_eq!(
        patched["routine"]["runner"],
        json!({"kind": "command", "program": "/bin/sh", "args": ["-c", "true"], "cwd": "/tmp"})
    );

    let scripts = tempfile::tempdir().unwrap();
    let runnable = conditional_state(pool.clone(), scripts.path());
    let Json(ran) = run_routine_now(State(runnable), Path(attached.id.clone()))
        .await
        .expect("run-now runs a command runner through the common claim");
    assert_eq!(ran["outcome"]["action"], "command", "{ran}");
    assert_eq!(ran["outcome"]["status"], "succeeded", "{ran}");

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
