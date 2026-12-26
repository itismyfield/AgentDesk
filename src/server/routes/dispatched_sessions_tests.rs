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
        .on_thread_start(rig.thread_installer(NODE, KEY, SESSION))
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
                mode: EndpointMode::UserDefault,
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

fn idle_bound_execution(
    rig: &session_host::herdr_socket_rig_tests::HerdrRig,
    owner: &crate::db::dispatched_sessions::hosted_execution::HostedOwner,
    nonce: &str,
) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use session_host::herdr_socket_rig_tests::{KEY, NODE, PANE, SESSION};

    let mut execution = test_support::record(owner, nonce, HostedState::Bound);
    let mut pane = test_support::location(PANE);
    pane.execution_node = NODE.into();
    pane.endpoint_config_key = KEY.into();
    pane.socket_addr = rig.socket().display().to_string();
    pane.named_session = SESSION.into();
    execution.location = Some(pane);
    let mut expected = rig.expected(nonce);
    expected.binding_provider = owner.provider.clone();
    execution.expected = Some(expected);
    execution
}

#[tokio::test]
async fn one_hour_idle_candidates_select_only_bound_routine_threads_pg() {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, wire};
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig;
    use serde_json::json;
    use session_host::herdr_socket_rig_tests::{HerdrRig, NODE};

    if !herdr_termination_rig::in_child(
        concat!(
            module_path!(),
            "::one_hour_idle_candidates_select_only_bound_routine_threads_pg"
        ),
        848401,
    ) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let mut state = pg_route_state(pool.clone(), None);
    let config = Arc::make_mut(&mut state.config);
    config.runtime.herdr_terminate_enabled = Some(true);
    crate::config_live_reload::install(config.clone());
    sqlx::query("INSERT INTO agents (id, name) VALUES ('routine-owner', 'routine-owner')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO routines (id, agent_id, script_ref, name) VALUES ('fixture', 'routine-owner', 'script', 'test')")
        .execute(&pool).await.unwrap();
    let mut keys = Vec::new();
    for (provider, channel, thread) in [
        ("claude", "848401", false),
        ("codex", "848402", false),
        ("claude", "1234567891234567", true),
        ("codex", "1234567891234568", true),
    ] {
        let mut owner = owner(channel);
        owner.provider = provider.into();
        owner.owner_node = NODE.into();
        owner.runtime_root = root.path().display().to_string();
        owner.logical_key = format!("AgentDesk-{provider}-idle8484");
        if thread {
            owner.logical_key.push_str(&format!("-t{channel}"));
            sqlx::query("INSERT INTO routine_runs (id, routine_id, status, action, result_json) VALUES ($1, 'fixture', 'succeeded', 'agent', $2)")
                .bind(channel)
                .bind(json!({"reason":"input_enqueued", "provider":provider, "agent_id":"routine-owner", "input_thread_id":channel}))
                .execute(&pool).await.unwrap();
        }
        std::fs::write(
            session_host::session_temp_path(&owner.logical_key, "host_kind"),
            "herdr",
        )
        .unwrap();
        let execution = idle_bound_execution(&rig, &owner, &format!("{channel:0>32}"));
        let key = format!(
            "{provider}/{}/{NODE}:{}",
            owner.discord_token_hash, owner.logical_key
        );
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id,
                                   thread_channel_id, agent_id, instance_id, hosted_execution, status, last_heartbeat)
             VALUES ($1, $2, 'discord_channel', $3, $4, $5, 'routine-owner', $6, $7, 'idle', NOW() - INTERVAL '1 hour')",
        )
        .bind(&key).bind(provider).bind(&owner.discord_token_hash).bind(channel)
        .bind(thread.then_some(channel)).bind(NODE).bind(wire(&execution))
        .execute(&pool).await.unwrap();
        keys.push(key);
    }
    let page = serde_json::from_value(json!({"keys": keys})).unwrap();
    let Json(reply) = super::idle_cleanup_candidates(
        axum::extract::State(state),
        axum::http::HeaderMap::new(),
        Json(page),
    )
    .await
    .unwrap();
    let reply = serde_json::to_value(reply).unwrap();
    let selected: Vec<_> = keys
        .iter()
        .map(|key| reply["decisions"][key]["supported"].as_bool().unwrap())
        .collect();
    assert_eq!(selected, [false, false, true, true], "{reply}");
    pool.close().await;
    db.drop().await;
}

#[test]
fn herdr_idle_scan_retires_routine_threads_after_one_hour_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_scan_retires_routine_threads_after_one_hour_pg"
        ),
        IdleScanCase::RoutineThread,
    );
}

#[test]
fn herdr_idle_scan_retires_an_ordinary_thread_and_keeps_its_conversation_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_scan_retires_an_ordinary_thread_and_keeps_its_conversation_pg"
        ),
        IdleScanCase::OrdinaryThread,
    );
}

#[test]
fn herdr_idle_scan_retires_a_session_with_background_rows_left_open_pg() {
    check_herdr_idle_scan(
        concat!(
            module_path!(),
            "::herdr_idle_scan_retires_a_session_with_background_rows_left_open_pg"
        ),
        IdleScanCase::LeftOpenBackgroundRow,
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

#[test]
fn rex_idle_claude_routine_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_claude_routine_pg"),
        IdleScanCase::RoutineThread,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_codex_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_codex_pg"),
        IdleScanCase::Codex,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_pending_input_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_pending_input_pg"),
        IdleScanCase::PendingInput,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_external_claude_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_external_claude_pg"),
        IdleScanCase::External,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_alongside_herdr_agy_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_alongside_herdr_agy_pg"),
        IdleScanCase::WithAgy,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_ordinary_thread_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_ordinary_thread_pg"),
        IdleScanCase::OrdinaryThread,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn hc_idle_ordinary_thread_pg() {
    check_idle_scan(
        concat!(module_path!(), "::hc_idle_ordinary_thread_pg"),
        IdleScanCase::OrdinaryThread,
        Some(session_host::HostKind::HerdrCore),
    );
}

#[test]
fn rex_idle_ended_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_ended_pg"),
        IdleScanCase::Ended,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_refused_destroy_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_refused_destroy_pg"),
        IdleScanCase::RefusedDestroy,
        Some(session_host::HostKind::Rex),
    );
}

#[test]
fn rex_idle_reappeared_pg() {
    check_idle_scan(
        concat!(module_path!(), "::rex_idle_reappeared_pg"),
        IdleScanCase::Reappeared,
        Some(session_host::HostKind::Rex),
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdleScanCase {
    Codex,
    PendingInput,
    External,
    WithAgy,
    Occupied,
    Unowned,
    Ended,
    RefusedDestroy,
    Reappeared,
    RoutineThread,
    OrdinaryThread,
    LeftOpenBackgroundRow,
    Budget,
    RepeatedRefusal,
}

pub(crate) fn scan_repeated_idle_refusal(name: &str) {
    check_herdr_idle_scan(name, IdleScanCase::RepeatedRefusal);
}

fn check_herdr_idle_scan(name: &str, case: IdleScanCase) {
    check_idle_scan(name, case, None);
}

fn check_idle_scan(name: &str, case: IdleScanCase, kind: Option<session_host::HostKind>) {
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        externally_owned, owner, wire,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::krx_session_host_test_host::herdr_termination_rig;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, KEY, NODE, PANE, PROVIDER, SESSION,
    };
    use crate::services::tui_prompt_dedupe::{
        self, TuiRuntimeBinding, binding_context, binding_events,
    };
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::{Value, json};
    use session_host::registry::session_core_rig_tests::FakeCore;
    use tower::ServiceExt;

    let thread = matches!(
        case,
        IdleScanCase::RoutineThread | IdleScanCase::OrdinaryThread
    );
    let codex = case == IdleScanCase::Codex;
    let provider = if codex { "codex" } else { "claude" };
    let (channel_id, logical) = if codex {
        (812807, "AgentDesk-codex-idle8128")
    } else if thread {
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
    let install = rig.thread_installer(NODE, KEY, SESSION);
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
            let shared = host_runtime::shared_on(&pool).await;
            let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
            if codex {
                shared.settings.write().await.provider = ProviderKind::Codex;
            }
            registry.register(provider.into(), shared.clone()).await;
            host::allow_channels(&shared, &[channel_id]).await;
            let mut state = pg_route_state(pool.clone(), None);
            state.health_registry = Some(registry.clone());
            let config = Arc::make_mut(&mut state.config);
            config.runtime.herdr_terminate_enabled = Some(true);
            config.runtime.herdr_turn_enabled = Some(true);
            crate::config_live_reload::install(config.clone());
            let mut owner = owner(&channel_id.to_string());
            owner.provider = provider.into();
            owner.logical_key = logical.into();
            owner.owner_node = NODE.into();
            owner.runtime_root = root.display().to_string();
            owner.discord_token_hash = if case == IdleScanCase::Unowned {
                "idle-fixture-former-bot".into()
            } else {
                shared.token_hash.clone()
            };
            let mut execution = idle_bound_execution(&rig, &owner, NONCE);
            let core = kind.map(FakeCore::start);
            let beside = matches!(case, IdleScanCase::OrdinaryThread | IdleScanCase::Ended);
            let _hosts = core.as_ref().map(|host| {
                let hosts = host.take_over(&mut execution, &[]);
                host.world().beside = beside;
                hosts
            });
            let key = format!("{provider}/{}/{NODE}:{logical}", owner.discord_token_hash);
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id,
                                     instance_id, hosted_execution, status, last_heartbeat, claude_session_id)
                 VALUES ($1, $7, 'discord_channel', $2, $3, $4, $5, 'idle', NOW() - INTERVAL '7 hours', $6)
                 RETURNING id",
            )
            .bind(&key)
            .bind(&owner.discord_token_hash)
            .bind(&owner.channel_id)
            .bind(NODE)
            .bind(wire(&execution))
            .bind(SID).bind(provider)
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
            std::fs::write(&marker, &execution.location.as_ref().unwrap().host).unwrap();
            if thread {
                sqlx::query("INSERT INTO agents (id, name) VALUES ('routine-owner', 'routine-owner')")
                    .execute(&pool).await.unwrap();
                sqlx::query("UPDATE sessions SET agent_id = 'routine-owner', thread_channel_id = channel_id WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
            }
            if case == IdleScanCase::LeftOpenBackgroundRow {
                sqlx::query("UPDATE sessions SET active_children = 1 WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO sessions (session_key, provider, status, parent_session_id, spawned_at) VALUES ($1, 'claude', 'turn_active', $2, NOW() - INTERVAL '20 days')")
                    .bind(format!("{key}:child:lost")).bind(id).execute(&pool).await.unwrap();
            }
            if case == IdleScanCase::RoutineThread {
                sqlx::query("UPDATE sessions SET last_heartbeat = NOW() - INTERVAL '75 minutes' WHERE id = $1")
                    .bind(id).execute(&pool).await.unwrap();
                assert!(!supported().await);
                sqlx::query("INSERT INTO routines (id, agent_id, script_ref, name) VALUES ('fixture', 'routine-owner', 'script', 'test')")
                    .execute(&pool).await.unwrap();
                sqlx::query("INSERT INTO routine_runs (id, routine_id, status, action, result_json) VALUES ('run', 'fixture', 'succeeded', 'agent', $1)")
                    .bind(json!({"reason":"input_enqueued", "provider":"claude", "agent_id":"other-agent", "input_thread_id":channel_id.to_string()}))
                    .execute(&pool).await.unwrap();
                assert!(!supported().await);
                let workspace = || async {
                    let mut tx=pool.begin().await.unwrap();
                    let (rows, busy)=crate::db::dispatched_sessions::hosted_execution::lock_idle_workspace_channel(
                        &mut tx, &channel_id.to_string()).await.unwrap();
                    tx.rollback().await.unwrap();
                    assert_eq!(rows.len(), 1);
                    (rows[0].1,busy)
                };
                assert_eq!(workspace().await,(false,false));
                sqlx::query("UPDATE routine_runs SET result_json = $1 WHERE id = 'run'")
                    .bind(json!({"reason":"input_enqueued", "provider":"claude", "agent_id":"routine-owner", "input_thread_id":channel_id.to_string()}))
                    .execute(&pool).await.unwrap();
                assert_eq!(workspace().await,(true,false));
                sqlx::query("UPDATE sessions SET status='awaiting_user' WHERE id=$1").bind(id).execute(&pool).await.unwrap();
                assert_eq!(workspace().await,(true,true));
                sqlx::query("UPDATE sessions SET status='idle' WHERE id=$1").bind(id).execute(&pool).await.unwrap();
            }
            assert!(supported().await);
            let idle_minutes = match case {
                IdleScanCase::RoutineThread => 60,
                IdleScanCase::Occupied | IdleScanCase::Unowned | IdleScanCase::Ended => {
                    let mut updated = (*state.config).clone();
                    updated.session_idle.close_minutes = 360;
                    crate::config_live_reload::install(updated);
                    360
                }
                _ => 90,
            };
            for (status, minutes) in [("turn_active", 420), ("idle", idle_minutes - 1), ("idle", idle_minutes), ("idle", idle_minutes + 1)] {
                sqlx::query("UPDATE sessions SET status = $2, last_heartbeat = NOW() - $3 * INTERVAL '1 minute' WHERE id = $1")
                    .bind(id).bind(status).bind(f64::from(minutes)).execute(&pool).await.unwrap();
                assert_eq!(supported().await, status == "idle" && minutes >= idle_minutes);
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
            launch.provider = provider.into();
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
            let path = if codex {
                projects.join("2026/01/01").join(format!("rollout-{SID}.jsonl"))
            } else {
                projects.join("project").join(format!("{SID}.jsonl"))
            };
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let at = chrono::Utc::now() - chrono::Duration::minutes(i64::from(idle_minutes + 1));
            let user = json!({"type":"user","uuid":"idle-user","sessionId":SID,"timestamp":at,"message":{"role":"user","content":"done"}});
            let end = json!({"type":"system","subtype":"turn_duration","sessionId":SID,"timestamp":at});
            let runtime_kind = if codex {
                use session_host::herdr_socket_rig_tests::codex_turn_event;
                std::fs::write(&path, codex_turn_event("task_complete", at)).unwrap();
                RuntimeHandoffKind::CodexTui
            } else {
                std::fs::write(&path, format!("{user}\n{end}\n")).unwrap();
                RuntimeHandoffKind::ClaudeTui
            };
            tui_prompt_dedupe::register_tmux_runtime_binding(logical, TuiRuntimeBinding {
                runtime_kind,
                output_path: path.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: Some(SID.into()),
                last_offset: 0,
                relay_last_offset: None,
            });
            if !codex { crate::services::claude_tui::activity::bind_source_for_tests(logical); }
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
                IdleScanCase::PendingInput => {
                    use crate::services::turn_orchestrator::queued_head::root_test_support::{human, queue};
                    let persistence = shared.queue_persistence_context(&ProviderKind::Claude);
                    let mailbox = shared.mailbox(channel);
                    let writer = mailbox.clone();
                    crate::services::discord::herdr_terminate::probe_after_fence(Box::new(move || Box::pin(async move {
                        let queued = writer.enqueue(human(31, 1, "waiting"), persistence).await;
                        assert!(queued.enqueued);
                    })));
                    scan.set_hosted_port(Some(registry));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(queue(&mailbox).await, [(31, "waiting".to_owned())]);
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(core.as_ref().unwrap().world().sessions[0].live);
                    pool.close().await;
                    db.drop().await;
                    return;
                }
                IdleScanCase::WithAgy => {
                    let mut agy = owner.clone();
                    agy.provider = "antigravity".into();
                    agy.channel_id = "812809".into();
                    agy.logical_key = "AgentDesk-antigravity-idle8128".into();
                    let record = idle_bound_execution(&rig, &agy, "81280900000000000000000000000001");
                    let key = format!("antigravity/{}/{NODE}:{}", agy.discord_token_hash, agy.logical_key);
                    std::fs::write(session_host::session_temp_path(&agy.logical_key, "host_kind"), "herdr").unwrap();
                    sqlx::query("INSERT INTO sessions (session_key,provider,identity_kind,discord_token_hash,channel_id,instance_id,hosted_execution,status,last_heartbeat) VALUES ($1,'antigravity','discord_channel',$2,$3,$4,$5,'idle',NOW()-INTERVAL '7 hours')")
                        .bind(key).bind(&agy.discord_token_hash).bind(&agy.channel_id).bind(NODE).bind(wire(&record)).execute(&pool).await.unwrap();
                    scan.set_hosted_port(Some(registry));
                }
                IdleScanCase::OrdinaryThread if kind == Some(session_host::HostKind::Rex) => {
                    scan.set_hosted_port(Some(registry));
                    let host = core.as_ref().unwrap();
                    host.world().sessions[0].report("working");
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    host.world().sessions[0].report("idle");
                    let world = host.shared_world();
                    crate::services::discord::herdr_terminate::probe_after_fence(Box::new(move || Box::pin(async move {
                        world.lock().unwrap().sessions[0].block_label = json!("replacement");
                    })));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert!(host.world().sessions[0].live);
                    host.world().sessions[0].block_label = json!(NONCE);
                }
                IdleScanCase::External | IdleScanCase::Codex | IdleScanCase::RoutineThread
                | IdleScanCase::OrdinaryThread | IdleScanCase::LeftOpenBackgroundRow
                | IdleScanCase::Budget => scan.set_hosted_port(Some(registry)),
                IdleScanCase::RepeatedRefusal => {
                    scan.set_hosted_port(Some(registry));
                    let mut recent = user.clone();
                    recent["timestamp"] = json!(chrono::Utc::now());
                    recent["uuid"] = json!("recent-input");
                    std::fs::write(&path, format!("{user}\n{end}\n{recent}\n")).unwrap();
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    let next = "81280600000000000000000000000002";
                    let mut launch = binding_context::execution_context("claude", NONCE).unwrap();
                    launch.execution_nonce = next.into();
                    let replacement = binding_context::PreparedIncarnation::create(launch).unwrap();
                    rig.provider_seen_without_children(&replacement.path);
                    std::fs::write(session_host::session_temp_path(logical, "spawn_nonce"), next).unwrap();
                    crate::services::claude::herdr_turn::hold(next).unwrap();
                    let rebound = idle_bound_execution(&rig, &owner, next);
                    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
                        .bind(id).bind(wire(&rebound)).execute(&pool).await.unwrap();
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert!(tui_prompt_dedupe::clear_tmux_runtime_binding(logical));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(read_row().await.unwrap(), preserved());
                    assert_eq!(closes(), 0);
                    pool.close().await;
                    db.drop().await;
                    return;
                }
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
                    scan.set_hosted_port(Some(registry));
                }
                IdleScanCase::RefusedDestroy => {
                    let host = core.as_ref().unwrap();
                    host.world().refuse_destroy = true;
                    scan.set_hosted_port(Some(registry));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert!(!host.world().sessions[0].destroyed);
                    assert_eq!(read_row().await.unwrap(), preserved());
                    host.world().refuse_destroy = false;
                }
                IdleScanCase::Reappeared => {
                    let host = core.as_ref().unwrap();
                    let world = host.shared_world();
                    crate::services::discord::herdr_terminate::probe_after_fence(Box::new(move || Box::pin(async move {
                        world.lock().unwrap().unseen = 1;
                    })));
                    scan.set_hosted_port(Some(registry));
                    crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                    assert_eq!(host.world().unseen, 0);
                    assert!(host.world().sessions[0].live);
                    assert_eq!(read_row().await.unwrap(), preserved());
                }
                IdleScanCase::Ended if core.is_some() => {
                    core.as_ref().unwrap().world().sessions[0].end(None);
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
            if core.is_none() || case == IdleScanCase::External {
                for (stored, managed) in [
                    (externally_owned(&execution, &path, SID), false),
                    (execution.clone(), true),
                ] {
                    sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE id = $1")
                        .bind(id).bind(wire(&stored)).execute(&pool).await.unwrap();
                    assert_eq!(supported().await, managed);
                    if !managed {
                        crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
                        assert_eq!(read_row().await.unwrap(), preserved());
                        assert_eq!(closes(), 0);
                        if let Some(core) = &core {
                            assert!(core.world().sessions[0].live);
                            pool.close().await;
                            db.drop().await;
                            return;
                        }
                    }
                }
            }
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            if let Some(core) = &core {
                {
                    let world = core.world();
                    assert!(!world.sessions[0].live);
                    let kept = world.sessions.iter().filter(|it| !it.destroyed).count();
                    assert_eq!((kept, world.beside), (usize::from(beside), beside));
                }
                assert_eq!(closes(), 0);
                assert_eq!(read_row().await.unwrap(), ("disconnected".into(), "retired".into(), SID.into()));
                if case == IdleScanCase::WithAgy {
                    let state: String = sqlx::query_scalar("SELECT hosted_execution->>'state' FROM sessions WHERE provider='antigravity'").fetch_one(&pool).await.unwrap();
                    assert_eq!(state, "bound");
                }
                pool.close().await;
                db.drop().await;
                return;
            }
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
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            assert_eq!(closes(), expected_closes);
            assert!(!supported().await);
            if thread {
                use crate::db::dispatched_sessions::{
                    delete_stale_thread_cleanup_row_pg, hosted_execution::load_cleanup_row_pg,
                    load_stale_thread_cleanup_rows_pg,
                };

                sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '6 days 23 hours' WHERE id=$1")
                    .bind(id).execute(&pool).await.unwrap();
                let row = load_cleanup_row_pg(&pool, id).await.unwrap().unwrap();
                assert!(!delete_stale_thread_cleanup_row_pg(&pool, &row).await.unwrap());
                assert!(load_stale_thread_cleanup_rows_pg(&pool).await.unwrap()
                    .iter().any(|(candidate, retained)| candidate.id == id && *retained));
                sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '7 days 1 second' WHERE id=$1")
                    .bind(id).execute(&pool).await.unwrap();
                assert_eq!(
                    delete_stale_thread_cleanup_row_pg(&pool, &row).await.unwrap(),
                    case == IdleScanCase::RoutineThread
                );
            }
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
            "api:unverified:unverified-claim"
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

fn adopted_record(
    root: &std::path::Path,
    transcript: &std::path::Path,
    (channel, sid, nonce): (u64, &str, &str),
) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    let mut owner = test_support::owner(&channel.to_string());
    owner.runtime_root = root.display().to_string();
    owner.logical_key = format!("AgentDesk-claude-ops-t{channel}");
    let record = test_support::record(&owner, nonce, HostedState::Bound);
    test_support::externally_owned(&record, transcript, sid)
}

const EXTERNAL_NODE: &str = "test-node";

struct ExternalPane {
    rig: session_host::herdr_socket_rig_tests::HerdrRig,
    _registry: session_host::herdr_registry_for_test::ForcedRegistry,
}

impl ExternalPane {
    fn start() -> Self {
        use crate::services::session_host::herdr_for_test::pane_probe::test_support::FakeOs;
        let rig = session_host::herdr_socket_rig_tests::HerdrRig::start();
        let _registry = rig.registry_as_on_this_thread(EXTERNAL_NODE, "herdr.default", "agentdesk");
        rig.use_process_os_for_tests(Arc::new(FakeOs::launched(vec![
            "HOME=/home/operator".into(),
        ])));
        Self { rig, _registry }
    }

    fn runs(
        &self,
        mut record: crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    ) -> crate::db::dispatched_sessions::hosted_execution::HostedExecution {
        use crate::db::dispatched_sessions::hosted_execution::HostedOwnership;
        use crate::services::session_host::herdr_for_test::contract::ServerWitness;
        use crate::services::session_host::herdr_for_test::provenance::StartIdentity;
        let start = StartIdentity::Darwin {
            seconds: 1_000,
            micros: 0,
        };
        let witness = ServerWitness {
            socket: self.rig.socket().into(),
            pid: 7,
            start,
        };
        let location = record.location.as_mut().unwrap();
        location.pane_id = session_host::herdr_socket_rig_tests::PANE.into();
        location.socket_addr = self.rig.socket().display().to_string();
        record.expected = Some(self.rig.expected(&record.execution_nonce));
        if let HostedOwnership::ExternalOwned(adoption) = &mut record.ownership {
            adoption.server_identity = witness.identity_text();
        }
        record
    }

    fn talks_in(root: &std::path::Path, sid: &str) -> std::path::PathBuf {
        use crate::services::session_host::herdr_socket_rig_tests::PROVIDER;
        let active = root.join("sessions").join(format!("{PROVIDER}.json"));
        std::fs::create_dir_all(active.parent().unwrap()).unwrap();
        let row = serde_json::json!({"pid": PROVIDER, "startedAt": 1_002_500, "sessionId": sid});
        std::fs::write(&active, row.to_string()).unwrap();
        active
    }
}

struct ExternalProgram {
    rig: session_host::herdr_socket_rig_tests::HerdrRig,
    _registry: session_host::herdr_registry_for_test::ForcedRegistry,
}

struct Running(
    session_host::herdr_for_test::pane_probe::test_support::FakeOs,
    Vec<String>,
);

impl session_host::herdr_for_test::pane_probe::ProcessOs for Running {
    fn argv(&self, _: u32) -> Result<Vec<String>, session_host::RestoreUnverified> {
        Ok(self.1.clone())
    }
    fn parent(&self, pid: u32) -> Result<u32, session_host::RestoreUnverified> {
        self.0.parent(pid)
    }
    fn start(
        &self,
        pid: u32,
    ) -> Result<
        session_host::herdr_for_test::provenance::ProcessStart,
        session_host::RestoreUnverified,
    > {
        self.0.start(pid)
    }
    fn environ(&self, pid: u32) -> Result<Vec<String>, session_host::RestoreUnverified> {
        self.0.environ(pid)
    }
    fn exec_path(&self, _: u32) -> Option<String> {
        None
    }
}

impl ExternalProgram {
    fn start() -> Self {
        use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, PANE};
        use serde_json::json;
        let rig = HerdrRig::start();
        let _registry = rig.registry_on_this_thread();
        rig.show_panes(&[PANE]);
        rig.foreground(&[std::process::id()]);
        rig.answer(
            "pane.get",
            json!({"type": "pane_info", "pane": {"pane_id": PANE, "terminal_id": "t1",
                "workspace_id": "w1", "tab_id": "w1:1", "focused": false,
                "agent_status": "idle", "revision": 7}}),
        );
        Self { rig, _registry }
    }

    fn run(&self, environ: Result<Vec<String>, session_host::RestoreUnverified>, argv: &[&str]) {
        use crate::services::session_host::herdr_for_test::pane_probe::{
            ProcessOs, test_support::FakeOs,
        };
        use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};
        let pid = std::process::id();
        let mut os = FakeOs::launched(Vec::new());
        os.environ = environ;
        os.parents.insert(pid, SHELL);
        let start = os.start(PROVIDER).unwrap();
        self.rig.use_process_os_for_tests(Arc::new(Running(
            os.starting(pid, &[start]),
            argv.iter().map(|arg| (*arg).to_owned()).collect(),
        )));
    }

    fn probe(
        &self,
        target: session_host::herdr::external_probe::ExternalTarget<'_>,
    ) -> Result<String, session_host::herdr::external_probe::ProbeRefusal> {
        session_host::herdr::external_probe::find_external(
            session_host::herdr_endpoints(),
            None,
            target,
            "probe",
        )
        .map(|session| session.provider_session_id)
    }
}

#[test]
fn an_external_claude_is_named_only_by_its_own_process() {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::RestoreUnverified;
    use crate::services::session_host::herdr::external_probe::{ExternalTarget, ProbeRefusal};
    use crate::services::session_host::herdr_for_test::pane_probe::test_support::{
        NONCE, env_naming,
    };
    use crate::services::session_host::herdr_socket_rig_tests::PANE;
    use serde_json::json;

    const SID: &str = "82650000-0000-4000-8000-000000000001";
    const OTHER: &str = "82650000-0000-4000-8000-000000000099";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _launchd_path = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "PATH",
        "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin".as_ref(),
    );
    let home = crate::config::runtime_root().unwrap().join("claude-home");
    let pid = std::process::id();
    let cwd = std::env::current_dir().unwrap();
    for session in [SID, OTHER] {
        let path = claude_transcript_path(&cwd, session, Some(&home)).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "{}\n").unwrap();
    }
    let active = home.join("sessions").join(format!("{pid}.json"));
    std::fs::create_dir_all(active.parent().unwrap()).unwrap();
    let record = |started_at: u64| {
        let record = json!({"pid": pid, "sessionId": SID, "startedAt": started_at});
        std::fs::write(&active, record.to_string()).unwrap();
    };
    record(1_002_500);

    let external = ExternalProgram::start();
    let outside = vec![format!("CLAUDE_CONFIG_DIR={}", home.display())];
    let pane = || external.probe(ExternalTarget::Pane(PANE));
    let unproven = |conversation: Option<&str>| {
        Err(ProbeRefusal::TranscriptUnproven {
            provider: ProviderKind::Claude,
            conversation: conversation.map(str::to_owned),
        })
    };

    external.run(Ok(outside.clone()), &["claude"]);
    assert_eq!(pane(), Ok(SID.to_owned()));
    let spelled = uuid::Uuid::parse_str(SID).unwrap();
    for wanted in [
        SID.to_owned(),
        spelled.simple().to_string(),
        spelled.urn().to_string(),
    ] {
        assert_eq!(
            external.probe(ExternalTarget::Session(&wanted)),
            Ok(SID.to_owned()),
            "{wanted}"
        );
    }
    assert_eq!(
        external.probe(ExternalTarget::Session(OTHER)),
        Err(ProbeRefusal::SessionNotUnique),
        "another session of the same directory"
    );
    assert_eq!(
        external.probe(ExternalTarget::Pane("w9-9")),
        Err(ProbeRefusal::PaneMissing)
    );

    external.rig.show_panes(&[PANE, "w1:p9"]);
    let answered_for_another = external.probe(ExternalTarget::Session(SID));
    assert!(
        matches!(&answered_for_another, Err(ProbeRefusal::SessionUnread(why)) if why.contains("w1:p9")),
        "{answered_for_another:?}"
    );
    external.rig.show_panes(&[PANE]);

    external.run(Ok(outside.clone()), &["claude", "--session-id", OTHER]);
    assert_eq!(
        pane(),
        unproven(Some(SID)),
        "a record of the pid's earlier process"
    );
    external.run(Ok(outside.clone()), &["claude"]);
    record(900_000);
    assert_eq!(pane(), unproven(None), "a record older than the process");
    std::fs::remove_file(&active).unwrap();
    assert_eq!(pane(), unproven(None));
    record(1_002_500);

    external.run(Ok(outside), &["agy"]);
    assert_eq!(pane(), Err(ProbeRefusal::ProviderUnsupported));
    let context = external.rig.context(NONCE);
    external.run(Ok(env_naming(&context)), &["claude"]);
    assert_eq!(pane(), Err(ProbeRefusal::ManagedPane));
    external.run(Err(RestoreUnverified::ProcessUnreadable), &["claude"]);
    assert!(matches!(pane(), Err(ProbeRefusal::ProviderUnverified(_))));
    assert!(external.rig.sends().is_empty());
}

#[test]
fn an_external_codex_child_rollout_is_never_its_parent() {
    use crate::services::codex_tui::rollout_index::{cached_indexed_rollouts, descendants};
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::herdr::external_probe::{ExternalTarget, ProbeRefusal};
    use crate::services::session_host::herdr_socket_rig_tests::PANE;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    const PARENT: &str = "82650000-0000-4000-8000-000000000011";
    const CHILD: &str = "82650000-0000-4000-8000-000000000012";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let home = std::fs::canonicalize(crate::config::runtime_root().unwrap()).unwrap();
    let day = home.join("sessions/2026/12/23");
    std::fs::create_dir_all(&day).unwrap();
    let open = |sid: &str, parent: Option<&str>| {
        let path = day.join(format!("rollout-{sid}.jsonl"));
        let row = json!({"type": "session_meta", "payload": {"id": sid, "cwd": "/work",
            "parent_thread_id": parent, "source": "cli"}});
        std::fs::write(&path, format!("{row}\n")).unwrap();
        std::fs::File::open(path).unwrap()
    };
    let external = ExternalProgram::start();
    external.run(
        Ok(vec![format!("CODEX_HOME={}", home.display())]),
        &["codex"],
    );
    let pane = || external.probe(ExternalTarget::Pane(PANE));

    let _child = open(CHILD, Some(PARENT));
    let unproven = ProbeRefusal::TranscriptUnproven {
        provider: ProviderKind::Codex,
        conversation: None,
    };
    assert_eq!(pane(), Err(unproven));
    let _parent = open(PARENT, None);
    assert_eq!(pane(), Ok(PARENT.to_owned()));

    let root = home.join("sessions");
    let child = day.join(format!("rollout-{CHILD}.jsonl"));
    let mode = |mode| {
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    std::fs::write(&child, std::fs::read(&child).unwrap()).unwrap();
    mode(0o000);
    cached_indexed_rollouts(&root);
    assert!(descendants(&root, PARENT).is_err(), "an unreadable child");
    mode(0o644);
    assert_eq!(
        descendants(&root, PARENT).unwrap(),
        vec![(CHILD.to_owned(), child)],
        "a child read again after a failed read"
    );
}

#[test]
fn an_adopted_thread_has_no_permit_until_its_server_is_proven_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external::{AdoptRow, adopt_external_pg};
    use crate::services::session_host::HerdrMutation;
    use crate::services::tui_o::ownership::execution;

    const THREAD: u64 = 826_571;
    const SID: &str = "82650000-0000-4000-8000-000000000071";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let transcript = root.join("projects/work").join(format!("{SID}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate_with_max_connections(4).await;
            let external = ExternalPane::start();
            let record = external.runs(adopted_record(&root, &transcript, (THREAD, SID, NONCE_P)));
            let row = AdoptRow {
                session_key: "claude/hash/test-node:permit",
                agent_id: None,
                cwd: "/work",
                record: &record,
            };
            adopt_external_pg(&pool, row, async { Ok(()) })
                .await
                .unwrap()
                .unwrap();
            let find_pane = session_host::herdr_registry::adopted_pane;
            assert!(session_host::adopted::register(
                record.clone(),
                find_pane,
                &pool
            ));
            let read =
                || execution::read_observation(&pool, "claude", THREAD, EXTERNAL_NODE, || Ok(true));

            let active = ExternalPane::talks_in(&root, SID);
            assert!(matches!(read().await, Ok(Some(_))));
            external.rig.serve_as(&[8]);
            assert!(
                matches!(read().await, Err(error) if error.temporary),
                "a replaced server"
            );
            external.rig.serve_as(&[7]);
            assert!(matches!(read().await, Ok(Some(_))));

            let target = session_host::herdr_endpoints().target(&record).unwrap();
            target
                .pin(HerdrMutation::Cancel(std::time::Duration::ZERO))
                .unwrap();
            std::fs::remove_file(active).unwrap();
            assert!(
                matches!(read().await, Err(error) if error.temporary),
                "nothing names the conversation the process runs"
            );
            assert!(
                target
                    .pin(HerdrMutation::Cancel(std::time::Duration::ZERO))
                    .is_err()
            );

            ExternalPane::talks_in(&root, "82650000-0000-4000-8000-000000000072");
            assert!(
                matches!(read().await, Ok(Some(_))),
                "its output still drains"
            );
            assert!(
                target
                    .pin(HerdrMutation::Cancel(std::time::Duration::ZERO))
                    .is_err(),
                "no key reaches another conversation"
            );
            pool.close().await;
            db.drop().await;
        });
}

#[tokio::test]
async fn a_pane_of_a_managed_execution_is_never_adopted_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external::{
        AdoptRefusal, AdoptRow, adopt_external_pg,
    };
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};

    const SID: &str = "82650000-0000-4000-8000-000000000081";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let transcript = root.join(format!("projects/work/{SID}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let owner = test_support::owner("826599");
    let managed = test_support::record(&owner, "managed-nonce", HostedState::Bound);
    test_support::insert_session(&pool, &managed).await;
    let mut record = adopted_record(&root, &transcript, (826_581, SID, NONCE_P));
    record.location.as_mut().unwrap().endpoint_config_key = "herdr.renamed".into();
    let row = AdoptRow {
        session_key: "claude/hash/test-node:rival",
        agent_id: None,
        cwd: "/work",
        record: &record,
    };
    assert_eq!(
        adopt_external_pg(&pool, row, async { Ok(()) })
            .await
            .unwrap(),
        Err(AdoptRefusal::SourceBound)
    );
    pool.close().await;
    db.drop().await;
}

const NONCE_P: &str = "82650000000000000000000000000071";

#[tokio::test]
async fn an_input_routed_before_the_release_is_not_kept_after_it_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external::{
        AdoptRow, adopt_external_pg, load_external_by_thread_pg,
    };
    use crate::services::cluster::intake_router_hook::owner_record::{
        AdmissionOutcome, custody,
        output::tests::payload,
        plan::{Plan, retire_external},
    };

    const SID: &str = "82650000-0000-4000-8000-000000000093";
    const THREAD: u64 = 826_593;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let transcript = root.join(format!("projects/work/{SID}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, "{}\n").unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    sqlx::query(
        "INSERT INTO agents(id, name, provider) VALUES('custody-agent', 'custody', 'claude')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let record = adopted_record(&root, &transcript, (THREAD, SID, NONCE_P));
    let row = AdoptRow {
        session_key: "claude/hash/test-node:released",
        agent_id: None,
        cwd: "/work",
        record: &record,
    };
    adopt_external_pg(&pool, row, async { Ok(()) })
        .await
        .unwrap()
        .unwrap();
    let thread = THREAD.to_string();
    let forward = |message: &'static str| {
        let (pool, thread) = (pool.clone(), thread.clone());
        async move {
            let input = payload(&thread, message, EXTERNAL_NODE);
            let plan = Plan {
                version: 1,
                home: EXTERNAL_NODE.into(),
                target: EXTERNAL_NODE.into(),
                home_proof: serde_json::json!({}),
                expected: None,
            };
            custody::forward_adopted(&pool, &input, &plan).await
        }
    };
    let kept = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT count(*) FILTER (WHERE status = 'pending'),
                    count(*) FILTER (WHERE user_msg_id = '90002')
             FROM intake_outbox WHERE channel_id = $1",
        )
        .bind(&thread)
        .fetch_one(&pool)
    };

    assert!(matches!(
        forward("90001").await.unwrap(),
        AdmissionOutcome::Inserted { .. }
    ));
    assert_eq!(kept().await.unwrap(), (1, 0), "a bound thread takes input");
    let observed = load_external_by_thread_pg(&pool, &thread)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retire_external(&pool, &observed, NONCE_P, "unbound").await,
        Ok(true)
    );
    assert!(forward("90002").await.is_err());
    assert_eq!(kept().await.unwrap(), (0, 0), "nothing waits for a release");
    pool.close().await;
    db.drop().await;
}

#[test]
fn adopted_parent_child_output_exactly_once() {
    use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
    use crate::db::dispatched_sessions::hosted_execution::external::{
        AdoptRefusal, AdoptRow, adopt_external_pg, load_external_by_thread_pg,
    };
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::cluster::intake_router_hook::owner_record::{
        AcquireOutcome, OwnerIdentity, acquire_owner_in_tx, plan::retire_external,
    };
    use crate::services::session_host::adopted;
    use crate::services::tui_o::cutover::{self, test_override::force_candidates};
    use crate::services::tui_o::ownership::{OwnershipGate, execution};
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::store::OStore;
    use crate::services::tui_o::writer::activation::test_hook;
    use crate::services::tui_o::writer::host::{self, HostParts, test_io::TestHost};
    use crate::services::tui_prompt_dedupe::binding_events;
    use serde_json::json;

    const PARENT: u64 = 826_500;
    const THREAD: u64 = 826_501;
    const NEXT: u64 = 826_502;
    const SID: &str = "82650000-0000-4000-8000-000000000001";
    const NONCE: &str = "82650000000000000000000000000001";
    const RIVAL_NONCE: &str = "82650000000000000000000000000002";
    const NODE: &str = "test-node";

    let _root = crate::config::TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let events = root.join("binding-log");
    std::fs::create_dir_all(&events).unwrap();
    let transcript = root.join("projects/work").join(format!("{SID}.jsonl"));
    let subagents = transcript.with_extension("").join("subagents");
    std::fs::create_dir_all(&subagents).unwrap();
    let (early, late) = (
        subagents.join("agent-early.jsonl"),
        subagents.join("agent-late.jsonl"),
    );
    let say = |path: &std::path::Path, id: &str, text: &str| {
        let row = json!({"type":"assistant","uuid":format!("row-{id}-{}", path.display()),
            "sessionId":SID,"isSidechain":path != transcript,"apiBlockIndex":0,
            "message":{"id":id,"role":"assistant","content":[{"type":"text","text":text}]}});
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(file, "{row}").unwrap();
    };
    say(&transcript, "past", "parent before adoption");
    say(&early, "past-child", "child before adoption");

    let prepare = move || binding_events::set_test_root(Some(&events));
    prepare();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(prepare)
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate_with_max_connections(4).await;
            let external = ExternalPane::start();
            ExternalPane::talks_in(&root, SID);
            let record = external.runs(adopted_record(&root, &transcript, (THREAD, SID, NONCE)));
            let rival = external.runs(adopted_record(&root, &transcript, (NEXT, SID, RIVAL_NONCE)));
            let adopt = |record: &HostedExecution| {
                let (pool, record) = (pool.clone(), record.clone());
                async move {
                    let key = format!("claude/hash/{NODE}:{}", record.owner.logical_key);
                    let row = AdoptRow {
                        session_key: &key,
                        agent_id: None,
                        cwd: "/work",
                        record: &record,
                    };
                    adopt_external_pg(&pool, row, async { Ok(()) }).await.unwrap()
                }
            };
            let claim = |thread: u64| {
                let pool = pool.clone();
                async move {
                    let id = OwnerIdentity::new("claude", &thread.to_string());
                    let mut tx = pool.begin().await.unwrap();
                    let outcome = acquire_owner_in_tx(&mut tx, &id, "other-node")
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                    outcome
                }
            };
            let (won, claimed) = tokio::join!(adopt(&record), claim(THREAD));
            if won.is_err() {
                assert!(matches!(claimed, AcquireOutcome::AcquiredLocal { .. }));
                assert_eq!(won, Err(AdoptRefusal::ThreadHasOwner));
                sqlx::query("DELETE FROM intake_session_owners").execute(&pool).await.unwrap();
                adopt(&record).await.unwrap();
            } else {
                assert!(matches!(claimed, AcquireOutcome::Blocked { .. }));
            }
            assert_eq!(adopt(&rival).await, Err(AdoptRefusal::SourceBound));

            let row = load_external_by_thread_pg(&pool, &THREAD.to_string()).await.unwrap().unwrap();
            assert!(adopted::register(record.clone(), session_host::herdr_registry::adopted_pane, &pool));
            let permit = execution::read_observation(&pool, "claude", THREAD, NODE, || Ok(true))
                .await.ok().flatten().unwrap();
            let source = adopted::source_id(&record.external().unwrap().parent);
            let io = TestHost::new([(THREAD, source)]);
            *io.permit.lock().unwrap() = Some(permit);
            let gate = Arc::new(OwnershipGate::default());
            gate.acquired();
            let boot = || {
                let forced = force_candidates(&[(PARENT, RuntimeHandoffKind::ClaudeTui)]);
                let snapshot = cutover::boot_snapshot().unwrap();
                if let Some(init) = OStore::existing(&root).and_then(|store| store.read_init(THREAD).unwrap()) {
                    snapshot.record_child_fixture(&init);
                }
                assert!(snapshot.adopt_external_thread(&record, RuntimeHandoffKind::ClaudeTui));
                forced
            };
            let run = || {
                let mut owned = cutover::boot_ownership();
                owned.retain(|(channel, ..)| *channel == THREAD);
                let handles = host::start_managed(ShadowProvider::Claude, true, owned, || HostParts {
                    io: io.clone(),
                    runtime_root: Some(root.clone()),
                    gate: gate.clone(),
                    readiness: host::process_readiness(),
                });
                assert_eq!(handles.len(), 1);
                handles
            };
            let stop = |hosts: Vec<host::ManagedWriterHandle>| async move {
                for host in hosts {
                    host.stop_and_join().await.unwrap();
                }
            };
            let posted = |text: &str| io.posts.to(THREAD).iter().filter(|post| post.contains(text)).count();
            let wait = |text: &'static str| {
                let io = io.clone();
                async move {
                    let seen = async {
                        while !io.posts.to(THREAD).iter().any(|post| post.contains(text)) {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    };
                    tokio::time::timeout(Duration::from_secs(20), seen).await.unwrap_or_else(|_| {
                        panic!("{text} was not posted: {:?} {:?}", io.posts.to(THREAD), io.alarms.0.lock().unwrap())
                    });
                }
            };

            let interrupted = boot();
            let reached = Arc::new(tokio::sync::Notify::new());
            let at_init = reached.clone();
            test_hook::set(THREAD, test_hook::Step::BeforeWrite, move || {
                at_init.notify_one();
                Err("stopped before init".into())
            });
            let hosts = run();
            tokio::time::timeout(Duration::from_secs(20), reached.notified()).await.unwrap();
            stop(hosts).await;
            drop(interrupted);
            assert_eq!(binding_events::binding_events_since(THREAD, 0).unwrap().len(), 1);
            say(&transcript, "gap", "parent while interrupted");
            say(&early, "gap-child", "child while interrupted");

            let first = boot();
            let hosts = run();
            wait("parent while interrupted").await;
            wait("child while interrupted").await;
            say(&late, "only-child", "child only");
            say(&transcript, "shared", "said by both");
            say(&late, "shared", "said by both");
            say(&late, "after-shared", "child after both");
            wait("child after both").await;
            wait("said by both").await;
            for round in 0..4 {
                let (id, text) = (format!("burst-{round}"), format!("last words {round}"));
                say(&subagents.join(format!("agent-{id}.jsonl")), &id, &text);
                host::drained(THREAD, Duration::from_secs(20)).await.unwrap();
                assert_eq!(posted(&text), 1, "{text}: {:?}", io.posts.to(THREAD));
            }
            stop(hosts).await;
            drop(first);
            assert_eq!(binding_events::binding_events_since(THREAD, 0).unwrap().len(), 1);

            say(&late, "down-child", "child while down");
            let restarted = boot();
            let hosts = run();
            wait("child while down").await;
            say(&early, "end-child", "last child line");
            say(&transcript, "end", "last parent line");
            wait("last child line").await;
            wait("last parent line").await;
            stop(hosts).await;
            drop(restarted);
            for text in [
                "parent while interrupted",
                "child while interrupted",
                "child only",
                "said by both",
                "child after both",
                "child while down",
                "last child line",
                "last parent line",
            ] {
                assert_eq!(posted(text), 1, "{text}: {:?}", io.posts.to(THREAD));
            }
            assert_eq!(posted("before adoption"), 0);

            sqlx::query("UPDATE sessions SET raw_provider_transcript_len_watermark = 9 WHERE id = $1")
                .bind(row.session_id())
                .execute(&pool)
                .await
                .unwrap();
            let (one, two) = tokio::join!(
                retire_external(&pool, &row, NONCE, "unbound"),
                retire_external(&pool, &row, NONCE, "unbound"),
            );
            assert_eq!([one, two].iter().filter(|done| **done == Ok(true)).count(), 1);
            adopted::forget(NONCE);
            let retired: (i64, String, Option<String>, String) = sqlx::query_as(
                "SELECT raw_provider_transcript_len_watermark, hosted_execution->>'state', claude_session_id,
                        hosted_execution#>>'{ownership,external_owned,provider_session_id}'
                 FROM sessions WHERE id = $1",
            )
            .bind(row.session_id())
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(retired, (0, "retired".into(), None, SID.into()));
            assert!(matches!(claim(THREAD).await, AcquireOutcome::Blocked { .. }));
            assert_eq!(adopt(&record).await, Err(AdoptRefusal::ThreadHasSession));
            assert!(adopt(&rival).await.is_ok());

            let day = root.join("codex/sessions/2026/12/23");
            std::fs::create_dir_all(&day).unwrap();
            let codex = |thread: u64, sid: &str| {
                let rollout = day.join(format!("rollout-{sid}.jsonl"));
                std::fs::write(&rollout, "{}\n").unwrap();
                let nonce = format!("{thread:032}");
                let mut record = adopted_record(&root, &rollout, (thread, sid, &nonce));
                record.owner.provider = "codex".into();
                record.source_ref.provider = "codex".into();
                record.expected.as_mut().unwrap().binding_provider = "codex".into();
                record.location.as_mut().unwrap().pane_id = format!("w-{thread}");
                record
            };
            for round in 0..8 {
                let shared = 826_510 + round;
                let sid = uuid::Uuid::new_v4().to_string();
                let record = codex(shared, &sid);
                let (won, claimed) = tokio::join!(adopt(&record), claim(shared));
                let claimed = matches!(claimed, AcquireOutcome::AcquiredLocal { .. });
                assert_ne!(won.is_ok(), claimed, "one owner across providers: {won:?}");
            }
            pool.close().await;
            db.drop().await;
        });
}
