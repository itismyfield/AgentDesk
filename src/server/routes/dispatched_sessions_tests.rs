use crate::services::session_host;
use std::{future::Future, io::Write, os::unix::fs::PermissionsExt, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};

use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::routes::api_transport_tests::pg_route_state;
use crate::services::discord::host_teardown_fixture_test_host as host_runtime;
use crate::services::discord::host_teardown_gate::test_support as host;

const WITNESS_DEADLINE: Duration = Duration::from_secs(10);

async fn witness_step<T>(label: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WITNESS_DEADLINE, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"))
}

fn install_missing_tmux_probe() -> (tempfile::TempDir, crate::config::TestEnvVarGuard) {
    install_tmux_probe("echo 'no server running on test socket' >&2\nexit 1")
}

fn install_tmux_probe(body: &str) -> (tempfile::TempDir, crate::config::TestEnvVarGuard) {
    let temp = tempfile::TempDir::new().expect("tmux probe dir");
    let binary = temp.path().join("tmux");
    let mut file = std::fs::File::create(&binary).expect("fake tmux");
    writeln!(file, "#!/bin/sh\n{body}").expect("fake tmux body");
    let mut permissions = std::fs::metadata(&binary)
        .expect("tmux metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&binary, permissions).expect("chmod tmux probe");
    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let path = std::env::join_paths(paths).expect("join tmux probe PATH");
    let guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "PATH",
        std::path::Path::new(&path),
    );
    (temp, guard)
}

#[test]
fn session_output_reads_bound_herdr_execution_pg() {
    check_bound_herdr_output(OutputOwnerCase::Assigned);
}

#[test]
fn session_output_reads_bound_herdr_execution_with_cluster_disabled_pg() {
    const CHILD: &str = "ADK_TEST_STANDALONE_HERDR_OUTPUT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        check_bound_herdr_output(OutputOwnerCase::Standalone);
        return;
    }
    let test_thread = std::thread::current();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            test_thread.name().unwrap(),
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn session_output_reads_bound_herdr_execution_with_null_instance_id_pg() {
    check_bound_herdr_output(OutputOwnerCase::UnassignedRow);
}

#[tokio::test(flavor = "current_thread")]
async fn session_output_of_a_tmux_only_row_is_not_attached_pg() {
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let calls = tempfile::NamedTempFile::new().unwrap();
    let (_probe, _path) = install_tmux_probe(&format!(
        "echo \"$@\" >> {}\necho legacy-tmux-screen",
        calls.path().display()
    ));
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let host = crate::services::platform::hostname_short();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, last_heartbeat)
         VALUES ($1, 'claude', 'idle', NOW()) RETURNING id",
    )
    .bind(format!("{host}:AgentDesk-claude-i8709"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let state = pg_route_state(pool.clone(), None);
    let app = axum::Router::new().nest(
        "/api",
        crate::server::routes::compose_api_router(state.clone()).with_state(state),
    );
    let uri = format!("/api/sessions/{id}/output?lines=5");
    let request = axum::http::Request::builder().uri(uri);
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], false, "{body}");
    assert_eq!(body["unavailable_reason"], "session_output_not_attached");
    assert_eq!(body["recent_output"], "", "{body}");
    let calls = std::fs::read_to_string(calls.path()).unwrap();
    assert_eq!(calls, "", "tmux calls");
    drop(app);
    pool.close().await;
    db.drop().await;
}

enum OutputOwnerCase {
    Assigned,
    Standalone,
    UnassignedRow,
}

fn check_bound_herdr_output(owner_case: OutputOwnerCase) {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, header};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use crate::config::session_hosts::{self, EndpointConfig, EndpointMode};
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        TOKEN, location, owner, record, wire,
    };
    use crate::services::cluster::node_registry;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, SESSION,
    };

    const NONCE: &str = "88400000000000000000000000000001";
    const OTHER_NONCE: &str = "88400000000000000000000000000002";
    const MARKER: &str = "isolated-bound-pane-output";
    const OTHER_MARKER: &str = "unrelated-pane-output";
    const AUTH: &str = "Bearer output-fixture-token";
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime_root = tempfile::tempdir().unwrap();
    let _root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        runtime_root.path(),
    );
    let rig = HerdrRig::start();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer(NODE, KEY, rig.socket(), SESSION))
        .build()
        .unwrap();
    runtime.block_on(async {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        let mut state = pg_route_state(pool.clone(), Some("output-fixture-token"));
        let config = Arc::make_mut(&mut state.config);
        config.cluster.enabled = !matches!(owner_case, OutputOwnerCase::Standalone);
        config.cluster.instance_id = Some(NODE.into());
        config.session_hosts.herdr.endpoints.insert(
            KEY.into(),
            EndpointConfig {
                mode: EndpointMode::LegacyDedicated,
                execution_node: NODE.into(),
                socket_path: rig.socket().to_owned(),
                herdr_home: rig.socket().parent().unwrap().to_owned(),
                herdr_session: SESSION.into(),
            },
        );
        let _boot_hosts = session_hosts::force_config_for_test(config);
        let instance_id = if config.cluster.enabled {
            node_registry::resolve_instance_id(&config.cluster)
        } else {
            let cluster = node_registry::bootstrap(config, Some(pool.clone())).await;
            assert_eq!(cluster.instance_id(), "single-node");
            cluster.instance_id().to_owned()
        };
        state.cluster_instance_id = Some(instance_id);
        let row_instance_id = match owner_case {
            OutputOwnerCase::UnassignedRow => None,
            _ => state.cluster_instance_id.as_deref(),
        };

        let mut owner = owner("88401234");
        owner.owner_node = session_hosts::local_node().unwrap();
        owner.runtime_root = runtime_root.path().display().to_string();
        let mut execution = record(&owner, NONCE, HostedState::Bound);
        let mut pane = location(PANE);
        pane.execution_node = NODE.into();
        pane.endpoint_config_key = KEY.into();
        pane.socket_addr = rig.socket().display().to_string();
        pane.named_session = SESSION.into();
        execution.location = Some(pane);
        execution.expected = Some(rig.expected(NONCE));
        let key = format!("claude/{TOKEN}/{NODE}:{}", owner.logical_key);
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                                   channel_id, instance_id, hosted_execution)
             VALUES ($1, 'claude', 'discord_channel', $2, $3, $4, $5) RETURNING id",
        )
        .bind(key)
        .bind(TOKEN)
        .bind(&owner.channel_id)
        .bind(row_instance_id)
        .bind(wire(&execution))
        .fetch_one(&pool)
        .await
        .unwrap();

        let app = axum::Router::new().nest(
            "/api",
            crate::server::routes::compose_api_router(state.clone()).with_state(state),
        );
        let request = |route: &str, auth: Option<&str>, forwarded_owner: Option<&str>| {
            let mut req = Request::builder().uri(format!("/api/sessions/{id}/{route}?lines=0"));
            if let Some(auth) = auth {
                req = req.header(header::AUTHORIZATION, auth);
            }
            if let Some(owner) = forwarded_owner {
                req = req
                    .header("x-agentdesk-forwarded-by", "output-gateway")
                    .header("x-agentdesk-session-owner", owner);
            }
            let call = app.clone().oneshot(req.body(Body::empty()).unwrap());
            async move {
                let response = witness_step("session output response", call).await.unwrap();
                let status = response.status();
                let bytes = witness_step(
                    "session output body",
                    to_bytes(response.into_body(), 512 * 1024),
                )
                .await
                .unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let reply = |pane: &str, text: &str| {
            json!({"type":"pane_read", "read":{
                "pane_id":pane,"workspace_id":"w1","tab_id":"w1:1","source":"recent_unwrapped",
                "format":"text","text":text,"revision":1,"truncated":false
            }})
        };
        rig.show_panes(&[PANE, "w1-2"]);
        rig.run_provider(&rig.context(NONCE), false);
        if !matches!(owner_case, OutputOwnerCase::Assigned) {
            rig.answer("pane.read", reply(PANE, MARKER));
            let (status, body) = request("output", Some(AUTH), None).await;
            drop(app);
            pool.close().await;
            db.drop().await;
            assert_eq!(status, StatusCode::OK, "protected hosted output: {body}");
            assert_eq!(body["backend"], "herdr");
            assert_eq!(body["recent_output"], MARKER);
            return;
        }

        rig.answer(
            "pane.read",
            reply(PANE, &format!("{}{MARKER}", "한".repeat(90_000))),
        );

        assert_eq!(
            request("output", None, None).await.0,
            StatusCode::UNAUTHORIZED
        );
        let (status, body) = request("output", Some(AUTH), Some(NODE)).await;
        assert_eq!(status, StatusCode::OK, "protected hosted output: {body}");
        assert_eq!(body["backend"], "herdr");
        assert_eq!(body["lines_effective"], 1);
        assert_eq!(body["truncated"], true);
        let output = body["recent_output"].as_str().unwrap();
        assert!(output.ends_with(MARKER));
        assert!((256 * 1024 - 2..=256 * 1024).contains(&output.len()));

        let assert_hidden = |(status, body): (StatusCode, Value)| {
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert!(body["recent_output"].is_null());
            assert!(!body.to_string().contains(OTHER_MARKER));
        };
        assert_hidden(request("output", Some(AUTH), Some("different-owner")).await);

        rig.show_panes(&["w1-2"]);
        rig.answer("pane.read", reply("w1-2", OTHER_MARKER));
        assert_hidden(request("output", Some(AUTH), None).await);

        rig.show_panes(&[PANE]);
        rig.run_provider(&rig.context(OTHER_NONCE), false);
        rig.answer("pane.read", reply(PANE, OTHER_MARKER));
        assert_hidden(request("output", Some(AUTH), None).await);
        let captures: Vec<_> = rig
            .requests()
            .into_iter()
            .filter(|call| call["method"] == "pane.read")
            .collect();
        assert_eq!(captures.len(), 1);
        assert_eq!(captures[0]["params"]["pane_id"], PANE);

        drop(app);
        pool.close().await;
        db.drop().await;
    });
}

/// A row a removed provider left behind lists as it was stored and is never torn down as another's.
#[tokio::test(flavor = "current_thread")]
async fn retired_provider_session_row_lists_and_reads_as_unsupported_pg() {
    use crate::services::provider::{ProviderKind, session_source::session_provider};
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (_tmux_probe, _path_guard) = install_missing_tmux_probe();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let host = crate::services::platform::hostname_short();
    for id in ["gemini", "grok", "opencode", "qwen"] {
        let tmux = format!("AgentDesk-{id}-dev");
        let key = format!("{id}/hash123/{host}:{tmux}");
        sqlx::query(
            "INSERT INTO sessions (channel_id, session_key, provider, status, last_heartbeat)
             VALUES ($1, $2, $1, 'idle', NOW())",
        )
        .bind(id)
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
        for stored in [Some(id), None] {
            assert_eq!(
                session_provider(stored, Some(&key), &tmux),
                Some(ProviderKind::Unsupported(id.to_string())),
                "stored={stored:?}"
            );
        }
    }
    let rows = crate::services::dispatched_sessions::list_dispatched_sessions_pg(&pool, true)
        .await
        .unwrap();
    let mut listed: Vec<_> = rows
        .iter()
        .filter_map(|row| row["provider"].as_str())
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, ["gemini", "grok", "opencode", "qwen"]);
    pool.close().await;
    pg_db.drop().await;
}

#[test]
fn herdr_idle_six_hour_scan_rechecks_occupancy_before_disconnect_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_six_hour_scan_rechecks_occupancy_before_disconnect_pg"
        ),
        IdleScanCase::Occupied,
    );
}

#[test]
fn herdr_idle_six_hour_scan_retires_a_channel_without_a_runtime_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_six_hour_scan_retires_a_channel_without_a_runtime_pg"
        ),
        IdleScanCase::Unowned,
    );
}

#[test]
fn herdr_idle_six_hour_scan_retires_an_ended_pane_without_another_close_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_six_hour_scan_retires_an_ended_pane_without_another_close_pg"
        ),
        IdleScanCase::Ended,
    );
}

#[test]
fn herdr_idle_scan_retires_only_routine_created_threads_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_scan_retires_only_routine_created_threads_pg"
        ),
        IdleScanCase::RoutineThread,
    );
}

#[test]
fn native_idle_tick_skips_unsupported_before_budget_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::native_idle_tick_skips_unsupported_before_budget_pg"
        ),
        IdleScanCase::Budget,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdleScanCase {
    Occupied,
    Unowned,
    Ended,
    RoutineThread,
    Budget,
}

fn check_herdr_idle_scan(name: &str, case: IdleScanCase) {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        location, owner, record, wire,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, PROVIDER, SESSION,
    };
    use crate::services::tui_prompt_dedupe::{
        self, TuiRuntimeBinding, binding_context, binding_events,
    };
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let (channel_id, logical) = if case == IdleScanCase::RoutineThread {
        (
            1_234_567_891_234_567,
            "AgentDesk-claude-idle8128-t1234567891234567",
        )
    } else {
        (812806, "AgentDesk-claude-idle8128")
    };
    const NONCE: &str = "81280600000000000000000000000001";
    const SID: &str = "81280600-0000-0000-0000-000000000001";
    if !herdr_termination_rig::in_child(name, channel_id) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let rig = Arc::new(HerdrRig::start());
    let events = root.join("binding-log");
    std::fs::create_dir_all(&events).unwrap();
    let install = rig.thread_installer(NODE, KEY, rig.socket(), SESSION);
    let prepare = move || {
        install();
        binding_events::set_test_root(Some(&events));
        std::mem::forget(crate::config::session_hosts::force_for_test(
            Some(NODE),
            &[],
        ));
    };
    prepare();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(prepare)
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate_with_max_connections(4).await;
            let (shared, registry) = host_runtime::runtime(&pool).await;
            host::allow_channels(&shared, &[channel_id]).await;
            let mut state = pg_route_state(pool.clone(), None);
            state.health_registry = Some(registry.clone());
            let config = Arc::make_mut(&mut state.config);
            config.runtime.herdr_terminate_enabled = Some(true);
            config.runtime.herdr_turn_enabled = Some(true);
            crate::config_live_reload::install(config.clone());
            let mut owner = owner(&channel_id.to_string());
            owner.logical_key = logical.into();
            owner.owner_node = NODE.into();
            owner.runtime_root = root.display().to_string();
            owner.discord_token_hash = if case == IdleScanCase::Unowned {
                "idle-fixture-former-bot".into()
            } else {
                shared.token_hash.clone()
            };
            let mut execution = record(&owner, NONCE, HostedState::Bound);
            let mut pane = location(PANE);
            pane.execution_node = NODE.into();
            pane.endpoint_config_key = KEY.into();
            pane.socket_addr = rig.socket().display().to_string();
            pane.named_session = SESSION.into();
            execution.location = Some(pane);
            execution.expected = Some(rig.expected(NONCE));
            let key = format!("claude/{}/{NODE}:{logical}", owner.discord_token_hash);
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id,
                                     instance_id, hosted_execution, status, last_heartbeat, claude_session_id)
                 VALUES ($1, 'claude', 'discord_channel', $2, $3, $4, $5, 'idle', NOW() - INTERVAL '7 hours', $6)
                 RETURNING id",
            )
            .bind(&key)
            .bind(&owner.discord_token_hash)
            .bind(&owner.channel_id)
            .bind(NODE)
            .bind(wire(&execution))
            .bind(SID)
            .fetch_one(&pool).await.unwrap();
            sqlx::query("UPDATE sessions SET raw_provider_session_id = $2 WHERE id = $1")
                .bind(id).bind(SID).execute(&pool).await.unwrap();
            if case == IdleScanCase::Budget {
                sqlx::query(
                    "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
                                           channel_id, instance_id, hosted_execution, status, last_heartbeat)
                     SELECT $1 || ':unsupported-' || n, 'claude', 'discord_channel', $2,
                            (812900 + n)::text, $1, '{\"schema\":99,\"state\":\"bound\"}'::jsonb,
                            'idle', NOW() - INTERVAL '9 hours' FROM generate_series(1, 65) n",
                )
                .bind(NODE).bind(&owner.discord_token_hash).execute(&pool).await.unwrap();
            }
            let app = axum::Router::new().nest(
                "/api",
                crate::server::routes::compose_api_router(state.clone()).with_state(state.clone()),
            );
            let supported = || {
                let app = app.clone();
                let key = key.clone();
                async move {
                    let request = Request::post("/api/sessions/idle-cleanup-candidates")
                        .header("content-type", "application/json")
                        .body(Body::from(json!({"keys":[key]}).to_string())).unwrap();
                    let response = app.oneshot(request).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
                    let page: Value = serde_json::from_slice(&bytes).unwrap();
                    page["decisions"][&key]["supported"].as_bool().unwrap()
                }
            };
            let manual_cleanup = || {
                let app = app.clone();
                let key = key.replace('/', "%2F").replace(':', "%3A");
                async move {
                    let request = Request::post(format!("/api/sessions/{key}/idle-cleanup"))
                        .header("content-type", "application/json")
                        .body(Body::from("{}")).unwrap();
                    let response = app.oneshot(request).await.unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
                    serde_json::from_slice::<Value>(&bytes).unwrap()
                }
            };
            let marker = session_host::session_temp_path(logical, "host_kind");
            for invalid in ["unknown", "tmux"] {
                std::fs::write(&marker, invalid).unwrap();
                assert!(!supported().await);
            }
            std::fs::write(&marker, "herdr").unwrap();
            if case == IdleScanCase::RoutineThread {
                sqlx::query("INSERT INTO agents (id, name) VALUES ('routine-owner', 'routine-owner')")
                    .execute(&pool).await.unwrap();
                sqlx::query("UPDATE sessions SET agent_id = 'routine-owner', thread_channel_id = channel_id WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
                assert!(!supported().await);
                sqlx::query("INSERT INTO routines (id, agent_id, script_ref, name) VALUES ('fixture', 'routine-owner', 'script', 'test')")
                    .execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO routine_runs (id, routine_id, status, action, result_json) VALUES ('run', 'fixture', 'succeeded', 'agent', $1)")
                    .bind(json!({"reason":"input_enqueued", "provider":"claude", "agent_id":"other-agent", "input_thread_id":channel_id.to_string()}))
                    .execute(&pool).await.unwrap();
                assert!(!supported().await);
                sqlx::query("UPDATE routine_runs SET result_json = $1 WHERE id = 'run'")
                    .bind(json!({"reason":"input_enqueued", "provider":"claude", "agent_id":"routine-owner", "input_thread_id":channel_id.to_string()}))
                    .execute(&pool).await.unwrap();
            }
            assert!(supported().await);
            for (status, children, hours) in [("turn_active", 0, 7), ("idle", 1, 7), ("idle", 0, 5), ("idle", 0, 7)] {
                sqlx::query("UPDATE sessions SET status = $2, active_children = $3, last_heartbeat = NOW() - $4 * INTERVAL '1 hour' WHERE id = $1")
                    .bind(id).bind(status).bind(children).bind(f64::from(hours)).execute(&pool).await.unwrap();
                assert_eq!(supported().await, status == "idle" && children == 0 && hours > 6);
            }
            sqlx::query("UPDATE sessions SET status = 'turn_active' WHERE id = $1")
                .bind(id).execute(&pool).await.unwrap();
            let refused = manual_cleanup().await;
            assert_eq!(refused["preserved_reason"], "session_occupied_or_recent");
            assert_eq!(refused["session_row_disconnected"], Value::Null);
            sqlx::query("UPDATE sessions SET status = 'idle' WHERE id = $1")
                .bind(id).execute(&pool).await.unwrap();
            let context = rig.context(NONCE);
            let mut launch = binding_context::execution_context("claude", NONCE).unwrap();
            launch.tmux_session = logical.into();
            launch.channel_id = Some(channel_id);
            launch.owner_runtime_root = owner.runtime_root.clone();
            launch.created_at = chrono::Utc::now() - chrono::Duration::hours(8);
            let projects = root.join("projects");
            launch.provider_root = Some(projects.clone());
            std::fs::remove_file(&context).unwrap();
            binding_context::PreparedIncarnation::create(launch).unwrap();
            std::fs::write(session_host::session_temp_path(logical, "spawn_nonce"), NONCE).unwrap();
            std::fs::write(session_host::session_temp_path(logical, "generation"), "1").unwrap();
            crate::services::claude::herdr_turn::hold(NONCE).unwrap();
            let path = projects.join("project").join(format!("{SID}.jsonl"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let at = chrono::Utc::now() - chrono::Duration::hours(7);
            let user = json!({"type":"user","uuid":"idle-user","sessionId":SID,"timestamp":at,"message":{"role":"user","content":"done"}});
            let end = json!({"type":"system","subtype":"turn_duration","sessionId":SID,"timestamp":at});
            std::fs::write(&path, format!("{user}\n{end}\n")).unwrap();
            tui_prompt_dedupe::register_tmux_runtime_binding(logical, TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(SID.into()),
                last_offset: 0,
                relay_last_offset: None,
            });
            crate::services::claude_tui::activity::bind_source_for_tests(logical);
            rig.show_panes(&[PANE]);
            rig.provider_seen_without_children(&context);
            let weak = Arc::downgrade(&rig);
            rig.on_reply(move |call| {
                if serde_json::to_value(call).unwrap()["method"] == herdr_termination_rig::SINGLE_PANE_TERMINATION {
                    let rig = weak.upgrade().unwrap();
                    rig.show_panes(&[]);
                    rig.exists(PROVIDER, false);
                }
            });
            let closes = || rig.requests().iter().filter(|call| call["method"] == herdr_termination_rig::SINGLE_PANE_TERMINATION).count();
            let mut scan = crate::services::dispatched_sessions::IdleCleanupScan::default();
            let ctx = (&state).into();
            let channel = poise::serenity_prelude::ChannelId::new(channel_id);
            let read_row = || {
                sqlx::query_as::<_, (String, String, String)>(
                    "SELECT status, hosted_execution->>'state', claude_session_id FROM sessions WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
            };
            let preserved = || ("idle".to_owned(), "bound".to_owned(), SID.to_owned());
            match case {
                IdleScanCase::RoutineThread | IdleScanCase::Budget => scan.set_hosted_port(Some(registry)),
                IdleScanCase::Occupied => {
                    let (active, busy) = host_runtime::runtime(&pool).await;
                    host::allow_channels(&active, &[channel_id]).await;
                    let token = host::busy_turn(&active, channel, logical).await;
                    scan.set_hosted_port(Some(busy));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert!(host::turn_kept(&active, channel, &token).await);
                    assert_eq!(closes(), 0);
                    scan.set_hosted_port(Some(registry));
                    rig.provider_seen(&context, true);
                    rig.foreground(&[PROVIDER, 30]);
                    let append = |records: &[Value]| {
                        let mut transcript = std::fs::read_to_string(&path).unwrap();
                        for record in records {
                            let mut record = record.clone();
                            record["sessionId"] = json!(SID);
                            record["timestamp"] = json!(at);
                            transcript += &format!("{record}\n");
                        }
                        std::fs::write(&path, transcript).unwrap();
                    };
                    append(&[
                        json!({"type":"user","uuid":"background-user","message":{"role":"user","content":"start it"}}),
                        json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[
                            {"type":"tool_use","id":"bg","name":"Bash","input":{"run_in_background":true}}]}}),
                        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"bg","content":"running"}]},
                            "toolUseResult":{"backgroundTaskId":"task-1"}}),
                        end.clone(),
                    ]);
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(closes(), 0);
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(supported().await);
                    let notice = "<task-notification>\n<task-id>task-1</task-id>\n<tool-use-id>bg</tool-use-id>\n<status>completed</status>\n</task-notification>";
                    append(&[
                        json!({"type":"user","origin":{"kind":"task-notification","producer":"session-task"},"message":{"content":notice}}),
                        end.clone(),
                    ]);
                }
                IdleScanCase::Unowned => {
                    scan.set_hosted_port(Some(registry.clone()));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());

                    let duplicate = host_runtime::shared_on(&pool).await;
                    host::allow_channels(&duplicate, &[channel_id]).await;
                    registry.register("claude".into(), duplicate.clone()).await;
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert_eq!(closes(), 0);
                    host::allow_channels(&shared, &[channel_id + 10]).await;
                    host::allow_channels(&duplicate, &[channel_id + 11]).await;

                    let (active, busy) = host_runtime::runtime(&pool).await;
                    host::allow_channels(&active, &[channel_id + 12]).await;
                    let token = host::nameless_turn(&active, channel).await;
                    scan.set_hosted_port(Some(busy));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(host::mailbox_turn_active(&active, channel).await);
                    assert!(!crate::services::provider::cancel_requested(Some(token.as_ref())));
                    assert_eq!(closes(), 0);

                    let disk = host_runtime::shared_on(&pool).await;
                    host::busy_turn(&disk, channel, logical).await;
                    assert!(host::inflight_needing_backfill(channel).exists());
                    scan.set_hosted_port(Some(registry));
                }
                IdleScanCase::Ended => {
                    rig.show_panes(&[]);
                    rig.provider_seen(&context, true);
                    let reads = rig.exists_reads();
                    scan.set_hosted_port(Some(registry.clone()));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(rig.exists_reads() - reads, 1, "observe once without a close");
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert_eq!(closes(), 0);
                    rig.provider_seen(&context, false);

                    let (active, busy) = host_runtime::runtime(&pool).await;
                    host::allow_channels(&active, &[channel_id]).await;
                    let token = host::nameless_turn(&active, channel).await;
                    scan.set_hosted_port(Some(busy));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(host::mailbox_turn_active(&active, channel).await);
                    assert!(!crate::services::provider::cancel_requested(Some(token.as_ref())));
                    assert_eq!(closes(), 0);
                    scan.set_hosted_port(Some(registry));
                }
            }
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            let expected_closes = usize::from(case != IdleScanCase::Ended);
            assert_eq!(closes(), expected_closes);
            assert_eq!(read_row().await.unwrap(), ("disconnected".into(), "retired".into(), SID.into()));
            let selectors = crate::db::dispatched_sessions::load_provider_session_ids_pg(
                &pool, &key, Some("claude"),
            ).await.unwrap().unwrap();
            assert_eq!(selectors.claude_session_id.as_deref(), Some(SID));
            assert_eq!(selectors.raw_provider_session_id.as_deref(), Some(SID));
            if case == IdleScanCase::Budget {
                let untouched: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM sessions WHERE instance_id = $1 AND status = 'idle'
                     AND hosted_execution->>'schema' = '99'",
                )
                .bind(NODE).fetch_one(&pool).await.unwrap();
                assert_eq!(untouched, 65);
            }
            if case == IdleScanCase::RoutineThread {
                use crate::db::dispatched_sessions::{
                    delete_stale_thread_cleanup_row_pg, hosted_execution::load_cleanup_row_pg,
                    load_stale_thread_cleanup_rows_pg,
                };

                let row = load_cleanup_row_pg(&pool, id).await.unwrap().unwrap();
                assert!(!delete_stale_thread_cleanup_row_pg(&pool, &row).await.unwrap());
                assert!(!load_stale_thread_cleanup_rows_pg(&pool).await.unwrap()
                    .iter().any(|candidate| candidate.id == id));
            }
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            assert_eq!(closes(), expected_closes);
            assert!(!supported().await);
            pool.close().await;
            db.drop().await;
        });
}

#[test]
fn force_kill_audits_the_resolved_target_and_verified_actor_once_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let mut runtime = tokio::runtime::Builder::new_current_thread();
    let runtime = runtime.enable_all().build().unwrap();
    crate::services::provider::cancel_token_cleanup::executor::with_real_pid_kill(|| {
        runtime.block_on(audited_process_force_kills())
    });
}

async fn audited_process_force_kills() {
    use crate::services::process::reaping::CommandReapExt;
    use axum::body::Body;
    use std::process::{Command, Stdio};
    use tower::ServiceExt;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let (shared, registry) = host_runtime::runtime(&pool).await;
    let mut state = pg_route_state(pool.clone(), None);
    state.health_registry = Some(registry);
    for (index, (authenticated, outcome)) in [
        (false, "completed"),
        (true, "completed"),
        (true, "incomplete"),
    ]
    .into_iter()
    .enumerate()
    {
        let channel = 864_600_000_000_000_100 + index as u64;
        let key = format!("fixture:AgentDesk-claude-audit-{index}");
        let turn = poise::serenity_prelude::ChannelId::new(channel);
        let token = host::nameless_turn(&shared, turn).await;
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, active_turn_nonce,
                                   thread_channel_id, last_heartbeat)
             VALUES ($1, 'claude', 'turn_active', $2, $3, NOW())",
        )
        .bind(&key)
        .bind(token.turn_nonce())
        .bind(channel.to_string())
        .execute(&pool)
        .await
        .unwrap();
        if outcome == "incomplete" {
            sqlx::query("ALTER TABLE sessions ADD CHECK (status <> 'disconnected') NOT VALID")
                .execute(&pool)
                .await
                .unwrap();
        }
        Arc::make_mut(&mut state.config).server.auth_token =
            authenticated.then(|| "fixture-bearer".into());
        let app =
            crate::server::routes::compose_api_router(state.clone()).with_state(state.clone());
        let force_kill = async |target: &str| {
            let mut request = axum::http::Request::post(format!("/sessions/{target}/force-kill"))
                .header("content-type", "application/json")
                .header("X-Agent-Id", "unverified-claim");
            if authenticated {
                request = request.header("authorization", "Bearer fixture-bearer");
            }
            let body = Body::from(r#"{"reason":"private operator note"}"#);
            let response = app.clone().oneshot(request.body(body).unwrap());
            response.await.unwrap().status()
        };
        let audits = async || -> Vec<(String, String, String, serde_json::Value)> {
            sqlx::query_as(
                "SELECT entity_type, entity_id, actor, detail FROM audit_logs
                 WHERE action = 'force_kill' ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        assert_eq!(force_kill("missing:absent").await, StatusCode::NOT_FOUND);
        assert_eq!(force_kill(&key).await, StatusCode::CONFLICT);
        assert!(host::mailbox_turn_active(&shared, turn).await);
        assert_eq!(audits().await.len(), index, "a refusal is not audited");

        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn_reaping()
            .unwrap();
        token.store_child_pid(child.id());
        let (expected, stored) = match outcome {
            "completed" => (StatusCode::OK, "disconnected"),
            _ => (StatusCode::CONFLICT, "turn_active"),
        };
        assert_eq!(force_kill(&key).await, expected, "{outcome}");
        assert!(!child.wait().unwrap().success(), "{outcome}");
        assert_eq!(dispatched_row(&pool, &key).await["status"], stored);
        let mut detail = serde_json::json!({"session_key": key, "channel_id": channel.to_string(), "outcome": outcome});
        let actor = if authenticated {
            "api:server-admin"
        } else {
            detail["auth_strength"] = serde_json::json!("none");
            "api:unauthenticated"
        };
        let rows = audits().await;
        assert_eq!(rows.len(), index + 1, "{outcome}");
        assert_eq!(rows[index], ("session".into(), key, actor.into(), detail));
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn fenced_late_hook_skips_the_status_change_hook_pg() {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let key = format!(
        "{}:AgentDesk-claude-7335",
        crate::services::platform::hostname_short()
    );
    let seed = "INSERT INTO sessions (session_key, provider, status, active_turn_nonce,
                  hosted_execution, last_heartbeat)
                VALUES ($1, 'claude', 'disconnected', 't1', '{\"state\":\"retired\"}',
                        NOW() - INTERVAL '1 hour')";
    sqlx::query(seed).bind(&key).execute(&pool).await.unwrap();
    let state = pg_route_state(pool.clone(), None);
    let read = "SELECT status || '/' || active_turn_nonce || '/'
                  || (last_heartbeat < NOW() - INTERVAL '30 minutes')::TEXT
                FROM sessions WHERE session_key = $1";
    for (nonce, row) in [
        (None, "disconnected/t1/true"),
        (Some("t2"), "turn_active/t2/false"),
    ] {
        let body = serde_json::json!({"session_key": key, "provider": "claude", "status": "working",
            "turn_start_nonce": nonce});
        let body = serde_json::from_value(body).unwrap();
        let answer = super::hook_session(
            State(state.clone()),
            axum::extract::Query(Default::default()),
            Json(body),
        );
        assert_eq!(answer.await.unwrap().0, StatusCode::OK);
        let seen: String = sqlx::query_scalar(read)
            .bind(&key)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(seen.as_str(), row, "{nonce:?}");
    }
    pg_db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn late_session_webhook_release_keeps_active_dispatch_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    sqlx::query("INSERT INTO kanban_cards (id, title) VALUES ('card', 'Card'), ('other', 'Other')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO task_dispatches (id, kanban_card_id, created_at) VALUES
         ('D1', 'card', '2026-01-01T00:00:00Z'),
         ('D2', 'card', '2026-01-01T00:00:01Z'),
         ('tie', 'card', '2026-01-01T00:00:01Z'),
         ('D3', 'card', '2026-01-01T00:00:02Z'),
         ('foreign', 'other', '2026-01-01T00:00:03Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let state = pg_route_state(pool.clone(), None);
    let host = crate::services::platform::hostname_short();
    let token = "discord_0123456789abcdef";
    for (key, thread) in [
        (format!("{host}:AgentDesk-claude-webhook"), None),
        (
            format!("claude/{token}/{host}:AgentDesk-claude-webhook-t81190201"),
            Some("81190201"),
        ),
    ] {
        let mut previous = serde_json::Value::Null;
        for (status, id, expected_status, expected_id, applied) in [
            ("disconnected", Some("D1"), "disconnected", None, true),
            ("working", Some("D1"), "turn_active", Some("D1"), true),
            ("working", Some("D2"), "turn_active", Some("D2"), true),
            ("working", Some("D1"), "turn_active", Some("D2"), false),
            ("working", Some("tie"), "turn_active", Some("D2"), false),
            ("working", Some("foreign"), "turn_active", Some("D2"), false),
            ("disconnected", None, "turn_active", Some("D2"), false),
            ("aborted", Some("  "), "turn_active", Some("D2"), false),
            ("disconnected", Some("D3"), "turn_active", Some("D2"), false),
            ("disconnected", Some("D2"), "disconnected", None, true),
        ] {
            let body = serde_json::json!({
                "session_key": key, "provider": "claude", "status": status,
                "dispatch_id": id, "session_info": status,
                "thread_channel_id": thread, "channel_id": thread,
                "identity_kind": thread.map(|_| "discord_channel"),
                "discord_token_hash": thread.map(|_| token),
            });
            let (code, _) = super::hook_session(
                State(state.clone()),
                axum::extract::Query(Default::default()),
                Json(serde_json::from_value(body).unwrap()),
            )
            .await
            .unwrap();
            assert_eq!(code, StatusCode::OK);
            let row: serde_json::Value =
                sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1")
                    .bind(&key)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let context = format!("{key} {status} {id:?}");
            assert_eq!(row["status"].as_str(), Some(expected_status), "{context}");
            assert_eq!(row["active_dispatch_id"].as_str(), expected_id, "{context}");
            if !applied {
                assert_eq!(row, previous, "{context}");
            }
            previous = row;
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn idle_cleanup_refuses_missing_and_future_host_proof_without_mutation_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = pg_route_state(pool.clone(), None);
    for (case, proof) in [
        ("missing", None),
        (
            "future",
            Some(serde_json::json!({"schema":99,"state":"bound"})),
        ),
    ] {
        let key = format!("fixture:AgentDesk-claude-{case}");
        sqlx::query("INSERT INTO sessions (session_key, provider, status, last_heartbeat, hosted_execution, claude_session_id)
                      VALUES ($1, 'claude', 'idle', NOW() - INTERVAL '8 hours', $2, 'saved')")
            .bind(&key).bind(proof).execute(&pool).await.unwrap();
        let before = dispatched_row(&pool, &key).await;
        let (status, Json(body)) = super::cleanup_idle_session(
            State(state.clone()),
            Default::default(),
            Path(key.clone()),
            Json(serde_json::from_value(serde_json::json!({})).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        assert!(
            body["preserved_reason"].as_str().is_some(),
            "{case}: {body}"
        );
        assert_ne!(body["hosted_terminated"], true, "{case}: {body}");
        assert_eq!(dispatched_row(&pool, &key).await, before);
    }
    pool.close().await;
    db.drop().await;
}

async fn dispatched_row(pool: &sqlx::PgPool, key: &str) -> serde_json::Value {
    sqlx::query_scalar("SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn stale_reconcile_with_no_terminal_witness_preserves_locked_dispatch_row_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let state = pg_route_state(pool.clone(), None);
    let key = "fixture:AgentDesk-claude-stale-reconcile";
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, last_heartbeat, claude_session_id)
                 VALUES ($1, 'claude', 'turn_active', NOW() - INTERVAL '8 hours', 'saved')",
    )
    .bind(key)
    .execute(&pool)
    .await
    .unwrap();
    let alias = "old-fixture:AgentDesk-claude-stale-reconcile-prior";
    sqlx::query(
        "INSERT INTO session_key_aliases (session_key, session_id)
                 SELECT $1, id FROM sessions WHERE session_key = $2",
    )
    .bind(alias)
    .bind(key)
    .execute(&pool)
    .await
    .unwrap();
    let before = dispatched_row(&pool, key).await;
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM sessions WHERE session_key = $1 FOR UPDATE")
        .bind(key)
        .execute(&mut *lock)
        .await
        .unwrap();

    for locator in [key, alias] {
        let (status, Json(body)) = witness_step(
            "stale reconciliation without a write lock",
            super::reconcile_stale_turn(State(state.clone()), Path(locator.into())),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["session_key"], key);
        assert_eq!(body["reconciled"], false);
        assert_eq!(body["reason"], "no_terminal_host_witness");
    }
    lock.rollback().await.unwrap();
    assert_eq!(dispatched_row(&pool, key).await, before);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn resume_keeps_selector_if_named_host_cannot_be_verified_pg() {
    use crate::services::discord::health::resume_ports;
    use crate::services::provider::ProviderKind;
    use crate::services::session_resume::{
        ResumePreviousOptions, ResumeRebindError, perform_resume_rebind,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (_, registry) = host_runtime::runtime(&pool).await;
    let channel = poise::serenity_prelude::ChannelId::new(812980);
    for (case, proof) in [
        ("absent", None),
        (
            "future",
            Some(serde_json::json!({"schema":99,"state":"bound"})),
        ),
    ] {
        let logical = format!("AgentDesk-claude-resume-{case}");
        let key = format!("fixture:{logical}");
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, hosted_execution,
                                           claude_session_id, raw_provider_session_id)
                     VALUES ($1, 'claude', 'idle', $2, 'kept', 'raw-kept')",
        )
        .bind(&key)
        .bind(proof)
        .execute(&pool)
        .await
        .unwrap();
        let before = dispatched_row(&pool, &key).await;
        let opts = ResumePreviousOptions {
            session_id: Some("81280600-0000-0000-0000-000000000001".into()),
            cwd: None,
        };
        let result = perform_resume_rebind(
            &pool,
            resume_ports(Some(&registry)),
            &key,
            Some(ProviderKind::Claude),
            Some(channel),
            &logical,
            &opts,
        )
        .await;
        assert!(
            matches!(result, Err(ResumeRebindError::HostUnsupported(_))),
            "{case}: {result:?}"
        );
        assert_eq!(dispatched_row(&pool, &key).await, before);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn resume_refuses_a_session_whose_runtime_runs_another_session_pg() {
    use crate::services::discord::health::resume_ports;
    use crate::services::provider::ProviderKind;
    use crate::services::session_resume::{
        ResumePreviousOptions, ResumeRebindError, perform_resume_rebind,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, registry) = host_runtime::runtime(&pool).await;
    let logical = "AgentDesk-claude-other-episode";
    let key = format!("fixture:{logical}");
    let channel = poise::serenity_prelude::ChannelId::new(812981);
    sqlx::query("INSERT INTO sessions (session_key, provider, status, claude_session_id, raw_provider_session_id)
                 VALUES ($1, 'claude', 'idle', 'saved', 'raw-saved')")
        .bind(&key).execute(&pool).await.unwrap();
    host::allow_channels(&shared, &[channel.get()]).await;
    let token = host::busy_turn(&shared, channel, "AgentDesk-claude-live-incarnation").await;
    let before = dispatched_row(&pool, &key).await;
    let opts = ResumePreviousOptions {
        session_id: Some("81280600-0000-0000-0000-000000000001".into()),
        cwd: None,
    };
    let result = perform_resume_rebind(
        &pool,
        resume_ports(Some(&registry)),
        &key,
        Some(ProviderKind::Claude),
        Some(channel),
        logical,
        &opts,
    )
    .await;
    assert!(
        matches!(result, Err(ResumeRebindError::ActiveTurn)),
        "{result:?}"
    );
    assert!(host::turn_kept(&shared, channel, &token).await);
    assert_eq!(dispatched_row(&pool, &key).await, before);
    pool.close().await;
    db.drop().await;
}

#[test]
fn transition_busy_response_exposes_retryable_korean_contract() {
    use crate::services::session_resume::ResumeRebindError;
    let (status, Json(body)) = ResumeRebindError::TransitionBusy.into_response();
    assert_eq!(status, StatusCode::CONFLICT);
    let error = body["error"]
        .as_str()
        .expect("busy response has error text");
    assert!(error.contains("3초"));
    assert!(error.contains("/resume을 다시 시도"));
}

#[test]
fn unrecognized_session_labels_do_not_override_recorded_provider() {
    use crate::services::provider::{ProviderKind, session_source::session_provider};
    let unknown = "s3-unregistered-codex-123";
    assert_eq!(session_provider(None, None, unknown), None);
    assert_eq!(
        session_provider(
            None,
            Some("codex/hash/host:s3-unregistered-codex-123"),
            unknown
        ),
        Some(ProviderKind::Codex),
    );
    assert_eq!(
        session_provider(
            Some("claude"),
            Some("codex/hash/host:s3-unregistered-codex-123"),
            unknown
        ),
        Some(ProviderKind::Claude),
    );
}
