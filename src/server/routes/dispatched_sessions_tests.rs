use crate::services::session_host;
use std::{future::Future, io::Write, os::unix::fs::PermissionsExt, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};

use super::{AppState, reconcile_stale_turn};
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

fn resume_transcript_home(cwd: &std::path::Path, session_id: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("resume Claude home");
    let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd,
        session_id,
        Some(home.path()),
    )
    .expect("resume transcript path");
    std::fs::create_dir_all(transcript.parent().unwrap()).expect("resume project directory");
    std::fs::write(transcript, b"{}\n").expect("resume transcript");
    home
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
        let refusal = crate::services::discord::host_teardown_gate::row_host_refusal(
            &pool,
            Some(id),
            None,
            &key,
            &tmux,
            "retired_provider_row",
        )
        .await;
        assert!(refusal.is_some_and(|reason| reason.contains("provider unknown")));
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

#[tokio::test(flavor = "current_thread")]
async fn precondition_changed_handler_contract_is_conflict_and_retryable_pg() {
    // Lock order E -> P: take the environment lock before the PostgreSQL test
    // lifecycle lock. PATH is restored by the guard, which drops first.
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (_tmux_probe, _path_guard) = install_missing_tmux_probe();
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let session_key = format!(
        "{}:AgentDesk-claude-5464003",
        crate::services::platform::hostname_short()
    );
    sqlx::query(
        "INSERT INTO sessions (
             channel_id, session_key, provider, status, active_dispatch_id,
             last_heartbeat, session_info
         ) VALUES ($1, $2, 'claude', 'turn_active', NULL,
                   NOW() - INTERVAL '1 hour', 'original')",
    )
    .bind("route-contract-channel")
    .bind(&session_key)
    .execute(&pool)
    .await
    .unwrap();

    let mut lock = pool.begin().await.expect("begin row-lock transaction");
    let locked: String =
        sqlx::query_scalar("SELECT session_key FROM sessions WHERE session_key = $1 FOR UPDATE")
            .bind(&session_key)
            .fetch_one(&mut *lock)
            .await
            .expect("lock route-contract session");
    assert_eq!(locked, session_key);

    let state = pg_route_state(pool.clone(), None);
    let task_session_key = session_key.clone();
    let task = tokio::spawn(async move {
        reconcile_stale_turn(State(state), Path(task_session_key))
            .await
            .unwrap()
    });
    witness_step("handler apply lock wait", async {
        loop {
            let blocked = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (
                     SELECT 1
                       FROM pg_stat_activity
                      WHERE datname = current_database()
                        AND state = 'active'
                        AND wait_event_type = 'Lock'
                        AND query LIKE 'UPDATE sessions%reconciled stale%'
                 )",
            )
            .fetch_one(&pool)
            .await
            .expect("inspect handler apply lock wait");
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;

    sqlx::query("UPDATE sessions SET provider = 'codex' WHERE session_key = $1")
        .bind(&session_key)
        .execute(&mut *lock)
        .await
        .expect("move provider while handler apply is blocked");
    lock.commit().await.expect("release handler apply");

    let (status, Json(body)) = witness_step("reconcile handler completion", task)
        .await
        .expect("reconcile handler task");
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["reason"], "precondition_changed");
    assert_eq!(body["retry"], true);
    assert!(body["message"].as_str().unwrap().contains("retry"));
    assert_eq!(body["diagnostic_at"], "after_failed_update");

    pool.close().await;
    pg_db.drop().await;
}

/// Idle cleanup keeps an unresolved Codex session and kills it only when its
/// native transcript and pane both prove idle.
#[tokio::test(flavor = "current_thread")]
async fn idle_kill_route_preserves_unobservable_session_and_kills_proven_idle_pg() {
    idle_kill_route_case(
        crate::services::provider::ProviderKind::Codex,
        crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        "transcript_unresolved",
        false,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn native_idle_tick_skips_unsupported_before_budget_pg() {
    idle_kill_route_case(
        crate::services::provider::ProviderKind::Codex,
        crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        "transcript_unresolved",
        true,
    )
    .await;
}

async fn idle_kill_route_case(
    provider: crate::services::provider::ProviderKind,
    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind,
    native_terminal: &str,
    unobservable_reason: &str,
    native_tick: bool,
) {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (tmux_probe, _path_guard) = install_tmux_probe(concat!(
        "[ \"$1\" = -u ] && shift\n",
        "dir=$(dirname \"$0\")\n",
        "case \"$1\" in\n",
        "has-session) echo \"$3\" >> \"$dir/probed\"; [ -e \"$dir/alive\" ] && exit 0; echo \"can't find session\" >&2; exit 1 ;;\n",
        "capture-pane) printf 'Ready for input (type message + Enter)\\n> \\n' ;;\n",
        "kill-session) echo \"$3\" >> \"$dir/killed\"; rm -f \"$dir/alive\" ;;\n",
        "esac",
    ));
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let _root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        runtime_root.path(),
    );
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let channel = format!("idle-pin-{}", uuid::Uuid::new_v4().simple());
    let tmux_name = format!("AgentDesk-{}-{channel}", provider.as_str());
    let session_key = format!(
        "{}:{tmux_name}",
        crate::services::platform::hostname_short()
    );
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, last_heartbeat)
         VALUES ($1, $2, 'idle', NOW() - INTERVAL '7 hours')",
    )
    .bind(&session_key)
    .bind(provider.as_str())
    .execute(&pool)
    .await
    .unwrap();
    std::fs::write(tmux_probe.path().join("alive"), "").unwrap();
    let killed_log = tmux_probe.path().join("killed");
    let mut state = pg_route_state(pool.clone(), None);
    if native_tick {
        state.cluster_instance_id = Some("idle-local".into());
        let hostname = crate::services::platform::hostname_short();
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, last_heartbeat, instance_id)
             SELECT $1 || ':AgentDesk-codex-' || test_name, 'codex', 'idle', NOW() - INTERVAL '10 hours', owner
             FROM (
                 SELECT 'unknown-' || n AS test_name, 'unknown-owner' AS owner FROM generate_series(1, 65) n
                 UNION ALL SELECT 'marker-' || n, 'idle-local' FROM generate_series(1, 65) n
                 UNION ALL SELECT 'excluded-thread-t999999999999999-dev', 'idle-local'
             ) candidates",
        )
        .bind(hostname)
        .execute(&pool)
        .await
        .unwrap();
        for n in 1..=65 {
            let marker = session_host::session_temp_path(
                &format!("AgentDesk-codex-marker-{n}"),
                "host_kind",
            );
            std::fs::write(marker, "herdr").unwrap();
        }
    }
    let kill = || {
        super::kill_tmux_session(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Path(session_key.clone()),
            Json(crate::services::dispatched_sessions::KillTmuxOptions {
                reason: Some("idle 7시간 초과 — 자동 정리".to_string()),
                minimum_idle_minutes: Some(360),
            }),
        )
    };
    // #5993: the preservation is an `idle_cleanup_preserved` event plus a WARN
    // line, never an operator-channel message.
    let preserved = || crate::services::observability::idle_cleanup_preserved_count(&session_key);
    let outbox_rows = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*)::bigint FROM message_outbox")
            .fetch_one(&pool)
            .await
            .unwrap()
    };

    // Unobservable: live tmux, idle-looking pane, but no resolvable transcript.
    for _ in 0..2 {
        let (status, Json(body)) = kill().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tmux_killed"], false, "{body}");
        assert_eq!(body["skipped_provider_activity_guard"], true, "{body}");
        assert_eq!(body["preserved_reason"], unobservable_reason, "{body}");
        assert!(
            !killed_log.exists(),
            "unobservable session must not be killed"
        );
    }
    assert_eq!(preserved(), 2, "every skip is recorded");
    assert_eq!(outbox_rows().await, 0, "no operator-channel message");

    // Observable idle: the bound native transcript and the pane agree.
    let transcript = runtime_root.path().join("native.jsonl");
    std::fs::write(&transcript, native_terminal).unwrap();
    assert_eq!(
        crate::services::tui_turn_state::observe_provider_jsonl_turn_state(&provider, &transcript),
        crate::services::tui_turn_state::TuiTurnState::Idle,
        "native terminal fixture must actually prove an idle turn"
    );
    let old = std::time::SystemTime::now() - Duration::from_secs(24 * 60 * 60);
    filetime::set_file_mtime(&transcript, filetime::FileTime::from_system_time(old)).unwrap();
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(
        &tmux_name,
        crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
            runtime_kind,
            output_path: transcript.to_string_lossy().into_owned(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: None,
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    if native_tick {
        let mut scan = crate::services::dispatched_sessions::IdleCleanupScan::default();
        let mut config = state.config.as_ref().clone();
        for configured_minutes in [Some(480), None] {
            config.session_hosts.herdr.idle_workspace_minutes = configured_minutes;
            let _boot = crate::config::session_hosts::force_config_for_test(&config);
            crate::server::maintenance_tick::run_idle_cleanup(&(&state).into(), &mut scan).await;
            if configured_minutes.is_some() {
                assert!(
                    !killed_log.exists(),
                    "the configured eight-hour limit must preserve the seven-hour session"
                );
            }
        }
        let probes = std::fs::read_to_string(tmux_probe.path().join("probed")).unwrap();
        assert!(
            probes
                .lines()
                .all(|target| target == format!("={tmux_name}:"))
        );
    } else {
        let (status, Json(body)) = kill().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tmux_killed"], true, "{body}");
    }
    crate::services::tui_prompt_dedupe::clear_tmux_runtime_binding(&tmux_name);
    assert_eq!(
        std::fs::read_to_string(&killed_log)
            .unwrap_or_default()
            .lines()
            .collect::<Vec<_>>(),
        [format!("={tmux_name}:")],
        "the proven idle session must be killed exactly once"
    );
    assert_eq!(preserved(), 2, "a proven-idle kill records no preservation");
    assert_eq!(outbox_rows().await, 0);

    pool.close().await;
    pg_db.drop().await;
}

/// With binding and marker gone, only a unique rollout matching the stored provider session id
/// lets idle cleanup kill; another session's rollout or several matches keep it with a diagnostic.
#[test]
fn idle_kill_route_reproves_codex_rollout_by_stored_session_id_pg() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (tmux_probe, _path_guard) = install_tmux_probe(concat!(
        "[ \"$1\" = -u ] && shift\n",
        "dir=$(dirname \"$0\")\n",
        "case \"$1\" in\n",
        "has-session) [ -e \"$dir/alive\" ] && exit 0; echo \"can't find session\" >&2; exit 1 ;;\n",
        "capture-pane) printf 'Ready for input (type message + Enter)\\n> \\n' ;;\n",
        "kill-session) echo \"$3\" >> \"$dir/killed\"; rm -f \"$dir/alive\" ;;\n",
        "esac",
    ));
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let _root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        runtime_root.path(),
    );
    // The rollout index is process-global and its test lock is a std mutex, held outside the async body.
    let _index = crate::services::codex_tui::rollout_index::lock_cache_for_tests();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(reprove_codex_rollout_cases(tmux_probe.path()));
}

async fn reprove_codex_rollout_cases(tmux_probe: &std::path::Path) {
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let state = pg_route_state(pool.clone(), None);
    let cwd = tempfile::TempDir::new().expect("codex cwd");
    let killed_log = tmux_probe.join("killed");

    // (rollout session ids on disk, expected kill, expected missing evidence, matches)
    let cases: [(&[&str], bool, Option<&str>, u64); 3] = [
        (&["sess-own", "other-session"], true, None, 0),
        (&["other-session"], false, Some("rollout_for_session_id"), 0),
        (
            &["sess-own", "sess-own"],
            false,
            Some("unique_rollout_for_session_id"),
            2,
        ),
    ];
    for (ids, expect_killed, missing, matching) in cases {
        let codex_home = tempfile::TempDir::new().expect("codex home");
        let day = codex_home.path().join("sessions/2026/11/06");
        std::fs::create_dir_all(&day).unwrap();
        // Later files are newer, so newest-file selection would pick another session.
        for (index, id) in ids.iter().enumerate() {
            let meta = serde_json::json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd.path()}});
            std::fs::write(
                day.join(format!("rollout-2026-11-06T00-00-0{index}-{id}.jsonl")),
                format!("{meta}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\"}}}}\n"),
            )
            .unwrap();
        }
        let home_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CODEX_HOME",
            codex_home.path(),
        );
        let tmux_name = format!("AgentDesk-codex-reprove-{}", uuid::Uuid::new_v4().simple());
        let session_key = format!(
            "{}:{tmux_name}",
            crate::services::platform::hostname_short()
        );
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, last_heartbeat,
                                   raw_provider_session_id, cwd)
             VALUES ($1, 'codex', 'idle', NOW() - INTERVAL '7 hours', 'sess-own', $2)",
        )
        .bind(&session_key)
        .bind(cwd.path().to_string_lossy().as_ref())
        .execute(&pool)
        .await
        .unwrap();
        std::fs::write(tmux_probe.join("alive"), "").unwrap();

        let (status, Json(body)) = super::kill_tmux_session(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Path(session_key.clone()),
            Json(crate::services::dispatched_sessions::KillTmuxOptions {
                reason: Some("idle 7시간 초과 — 자동 정리".to_string()),
                minimum_idle_minutes: Some(360),
            }),
        )
        .await;
        drop(home_guard);
        assert_eq!(status, StatusCode::OK);
        let killed = std::fs::read_to_string(&killed_log).unwrap_or_default();
        assert_eq!(
            killed.contains(&format!("={tmux_name}:")),
            expect_killed,
            "{ids:?}: {body}"
        );
        assert_eq!(body["tmux_killed"], expect_killed, "{ids:?}: {body}");
        if let Some(missing) = missing {
            assert_eq!(body["preserved_reason"], "transcript_unresolved", "{body}");
            let diagnostic = &body["transcript_diagnostic"];
            assert_eq!(diagnostic["missing"], missing, "{body}");
            assert_eq!(diagnostic["provider_session_id"], "sess-own", "{body}");
            assert_eq!(diagnostic["matching_rollouts"], matching, "{body}");
        }
    }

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum IdleScanCase {
    Occupied,
    Unowned,
    Ended,
    RoutineThread,
}

fn check_herdr_idle_scan(name: &str, case: IdleScanCase) {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        externally_owned, location, owner, record, wire,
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
                IdleScanCase::RoutineThread => scan.set_hosted_port(Some(registry)),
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
                }
            }
            crate::server::maintenance_tick::run_idle_cleanup(&ctx, &mut scan).await;
            let expected_closes = usize::from(case != IdleScanCase::Ended);
            assert_eq!(closes(), expected_closes);
            assert_eq!(read_row().await.unwrap(), ("disconnected".into(), "retired".into(), SID.into()));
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

#[tokio::test(flavor = "current_thread")]
async fn kill_tmux_route_checks_the_host_before_any_probe_or_write_pg() {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::db::dispatched_sessions::hosted_execution::test_support::{
        TOKEN, future_schema, owner, record, wire,
    };
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let (tmux_probe, _path_guard) = install_tmux_probe(concat!(
        "[ \"$1\" = -u ] && shift\n",
        "echo \"$*\" >> \"$(dirname \"$0\")/calls\"\n",
        "case \"$3\" in\n",
        "*probefail*) echo 'permission denied' >&2; exit 1 ;;\n",
        "esac\n",
        "echo \"can't find session: $3\" >&2; exit 1",
    ));
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let _root_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        runtime_root.path(),
    );
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let state = pg_route_state(pool.clone(), None);
    let host = crate::services::platform::hostname_short();
    let tmux = |n: &str| format!("AgentDesk-claude-guard-{n}");
    let key = |n: &str| format!("{host}:{}", tmux(n));
    let names = [
        "legacy",
        "pending",
        "bound",
        "retired",
        "unknown",
        "json-null",
        "traced",
        "alias-traced",
        "process",
        "unreadable-marker",
        "probefail",
        "changes-host",
        "changes-owner",
    ];
    for (index, n) in names.into_iter().enumerate() {
        let channel = format!("440{index}");
        let owner = owner(&channel);
        let raw = match n {
            "pending" => Some(wire(&record(&owner, "n1", HostedState::Pending))),
            "bound" => Some(wire(&record(&owner, "n1", HostedState::Bound))),
            "retired" => Some(wire(&record(&owner, "n1", HostedState::Retired))),
            "unknown" => Some(future_schema(&owner)),
            "json-null" => Some(serde_json::Value::Null),
            _ => None,
        };
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, last_heartbeat, identity_kind,
                                   discord_token_hash, channel_id, hosted_execution, claude_session_id)
             VALUES ($1, 'claude', 'idle', NOW() - INTERVAL '7 hours', 'discord_channel', $2, $3, $4, $5)",
        )
        .bind(key(n))
        .bind(TOKEN)
        .bind(&channel)
        .bind(raw)
        .bind(matches!(n, "changes-host" | "changes-owner").then_some(n))
        .execute(&pool)
        .await
        .unwrap();
    }
    let marker = session_host::session_temp_path(&tmux("traced"), "host_kind");
    std::fs::write(marker, "herdr").unwrap();
    sqlx::query(
        "INSERT INTO session_key_aliases (session_key, session_id)
         SELECT $1, id FROM sessions WHERE session_key = $2",
    )
    .bind(key("old-locator"))
    .bind(key("alias-traced"))
    .execute(&pool)
    .await
    .unwrap();
    let marker = |n| session_host::session_temp_path(&tmux(n), "host_kind");
    std::fs::write(marker("old-locator"), "herdr").unwrap();
    std::fs::write(marker("process"), "process").unwrap();
    std::fs::create_dir(marker("unreadable-marker")).unwrap();

    let Json(candidates) = super::idle_cleanup_candidates(
        State(state.clone()),
        axum::http::HeaderMap::new(),
        Json(
            serde_json::from_value(serde_json::json!({
                "keys": names.iter().map(|name| key(name)).collect::<Vec<_>>(),
            }))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    let candidates = serde_json::to_value(candidates).unwrap();
    for n in names {
        let decision = &candidates["decisions"][key(n)];
        assert_eq!(
            decision["supported"],
            matches!(n, "legacy" | "probefail" | "changes-host" | "changes-owner"),
            "{n}: {decision}"
        );
        if matches!(
            n,
            "pending" | "bound" | "retired" | "traced" | "alias-traced"
        ) {
            assert_eq!(
                decision["reason"], "herdr_idle_cleanup_requires_core",
                "{n}"
            );
        }
    }
    let mut forwarded = axum::http::HeaderMap::new();
    forwarded.insert(
        "x-agentdesk-forwarded-by",
        "candidate-reader".parse().unwrap(),
    );
    forwarded.insert("x-agentdesk-session-owner", "old-owner".parse().unwrap());
    let mut receiver = state.clone();
    receiver.cluster_instance_id = Some("different-owner".into());
    let Json(refused) = super::idle_cleanup_candidates(
        State(receiver),
        forwarded,
        Json(serde_json::from_value(serde_json::json!({"keys": [key("legacy")]})).unwrap()),
    )
    .await
    .unwrap();
    let refused = serde_json::to_value(refused).unwrap();
    assert_eq!(refused["decisions"][key("legacy")]["supported"], false);
    assert_eq!(
        refused["decisions"][key("legacy")]["reason"],
        "session_forward_owner_conflict"
    );
    assert!(!tmux_probe.path().join("calls").exists());
    let row = |n: &str| {
        let pool = pool.clone();
        let key = key(n);
        async move {
            sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1",
            )
            .bind(key)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let kill = |n: &str, reason: &str| {
        super::kill_tmux_session(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Path(key(n)),
            Json(crate::services::dispatched_sessions::KillTmuxOptions {
                reason: Some(reason.to_string()),
                minimum_idle_minutes: Some(360),
            }),
        )
    };

    sqlx::query(
        "INSERT INTO session_key_aliases (session_key, session_id)
         SELECT $1, id FROM sessions WHERE session_key = $2",
    )
    .bind(key("changed-host-alias"))
    .bind(key("changes-host"))
    .execute(&pool)
    .await
    .unwrap();
    std::fs::write(marker("changed-host-alias"), "herdr").unwrap();
    let before = row("changes-host").await;
    assert_eq!(before["claude_session_id"], "changes-host");
    let (status, Json(body)) = kill("changes-host", "idle 7시간 초과 — 자동 정리").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["preserved_reason"], "host_not_legacy_tmux", "{body}");
    assert_eq!(body["tmux_was_alive"], serde_json::Value::Null, "{body}");
    assert_eq!(body["tmux_killed"], false, "{body}");
    assert_eq!(row("changes-host").await, before);
    assert!(!tmux_probe.path().join("calls").exists());

    let set_owner = |owner: &str| {
        let pool = pool.clone();
        let owner = owner.to_owned();
        let session_key = key("changes-owner");
        async move {
            sqlx::query("UPDATE sessions SET instance_id = $1 WHERE session_key = $2")
                .bind(owner)
                .bind(session_key)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    set_owner("old-owner").await;
    let mut receiver = state.clone();
    receiver.cluster_instance_id = Some("old-owner".into());
    let mut forwarded = axum::http::HeaderMap::new();
    forwarded.insert(
        "x-agentdesk-forwarded-by",
        "candidate-reader".parse().unwrap(),
    );
    forwarded.insert("x-agentdesk-session-owner", "old-owner".parse().unwrap());
    let Json(admitted) = super::idle_cleanup_candidates(
        State(receiver.clone()),
        forwarded.clone(),
        Json(serde_json::from_value(serde_json::json!({"keys": [key("changes-owner")]})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(admitted).unwrap()["decisions"][key("changes-owner")]["supported"],
        true
    );
    set_owner("new-owner").await;
    let before = row("changes-owner").await;
    assert_eq!(before["claude_session_id"], "changes-owner");
    let (status, Json(body)) = super::kill_tmux_session(
        State(receiver),
        forwarded,
        Path(key("changes-owner")),
        Json(crate::services::dispatched_sessions::KillTmuxOptions {
            reason: Some("idle 7시간 초과 — 자동 정리".to_string()),
            minimum_idle_minutes: Some(360),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "session_forward_owner_conflict");
    assert_eq!(row("changes-owner").await, before);
    assert!(!tmux_probe.path().join("calls").exists());

    for n in names
        .into_iter()
        .filter(|n| !matches!(*n, "legacy" | "changes-host" | "changes-owner"))
    {
        let before = row(n).await;
        // A failed probe is preserved whatever the reason, forced ones included.
        let reason = if n == "probefail" {
            "operator cleanup"
        } else {
            "idle 7시간 초과 — 자동 정리"
        };
        let (status, Json(body)) = kill(n, reason).await;
        assert_eq!(status, StatusCode::OK, "{n}: {body}");
        assert_eq!(body["tmux_killed"], false, "{n}: {body}");
        assert_eq!(
            body["tmux_was_alive"],
            serde_json::Value::Null,
            "{n}: {body}"
        );
        assert_eq!(body["skipped_provider_activity_guard"], true, "{n}: {body}");
        let expected = if n == "probefail" {
            "tmux_probe_failed"
        } else {
            "host_not_legacy_tmux"
        };
        assert_eq!(body["preserved_reason"], expected, "{n}: {body}");
        assert_eq!(row(n).await, before, "{n}: no column may change");
    }
    let calls = std::fs::read_to_string(tmux_probe.path().join("calls")).unwrap_or_default();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [format!("has-session -t ={}:", tmux("probefail"))],
        "only a legacy row reaches tmux"
    );

    // Positive control: a legacy row whose tmux is gone is still reconciled.
    let (status, Json(body)) = kill("legacy", "idle 7시간 초과 — 자동 정리").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tmux_was_alive"], false, "{body}");
    assert_eq!(body["session_row_disconnected"], true, "{body}");
    assert_eq!(row("legacy").await["status"], "disconnected");

    pool.close().await;
    pg_db.drop().await;
}

/// Where `tmux` resolves: a live isolated server holding a same-name session, a missing
/// binary (exit 127), or a real binary with no server socket.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TmuxCondition {
    LiveServer,
    MissingBinary,
    NoServerSocket,
}
use TmuxCondition::{LiveServer, MissingBinary, NoServerSocket};

/// Every stored host state other than a confirmed legacy tmux row.
const NON_LEGACY: [&str; 8] = [
    "pending",
    "bound",
    "retired",
    "unknown",
    "json-null",
    "herdr",
    "marker-dir",
    "zellij",
];

/// A recording `tmux` on PATH and a private `TMUX_TMPDIR`, so no test touches a real server.
struct TmuxEnv {
    live: bool,
    real: std::path::PathBuf,
    sockets: tempfile::TempDir,
    probe: tempfile::TempDir,
    _guards: Vec<crate::config::TestEnvVarGuard>,
}

impl TmuxEnv {
    fn install(condition: TmuxCondition) -> Self {
        let real = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join("tmux"))
            .find(|path| path.is_file())
            .expect("the live and socketless conditions need a real tmux binary");
        let sockets = tempfile::TempDir::new().expect("tmux socket dir");
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let attached = crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock("TMUX");
        let mut guards = vec![set("TMUX_TMPDIR", sockets.path()), attached];
        unsafe { std::env::remove_var("TMUX") };
        let tail = match condition {
            MissingBinary => "exit 127".to_string(),
            _ => format!("exec '{}' \"$@\"", real.display()),
        };
        let record = "[ \"$1\" = -u ] && shift\necho \"$*\" >> \"$(dirname \"$0\")/calls\"";
        let (probe, path) = install_tmux_probe(&format!("{record}\n{tail}"));
        guards.push(path);
        let live = condition == LiveServer;
        Self {
            live,
            real,
            sockets,
            probe,
            _guards: guards,
        }
    }

    fn real_tmux(&self, args: &[&str]) -> bool {
        let mut command = std::process::Command::new(&self.real);
        command
            .args(args)
            .env("TMUX_TMPDIR", self.sockets.path())
            .env_remove("TMUX");
        let status = command.stderr(std::process::Stdio::null()).status();
        status.is_ok_and(|status| status.success())
    }

    fn start(&self, name: &str) {
        let args = ["new-session", "-d", "-s", name, "sleep 600"];
        assert!(
            !self.live || self.real_tmux(&args),
            "start live tmux {name}"
        );
    }

    fn alive(&self, name: &str) -> bool {
        self.real_tmux(&["has-session", "-t", &format!("={name}:")])
    }

    fn take_calls(&self) -> Vec<String> {
        let path = self.probe.path().join("calls");
        let calls = std::fs::read_to_string(&path).unwrap_or_default();
        let _ = std::fs::remove_file(path);
        calls.lines().map(str::to_string).collect()
    }
}

impl Drop for TmuxEnv {
    fn drop(&mut self) {
        let _ = self.real_tmux(&["kill-server"]);
    }
}

/// Runs one statement, binding every argument as nullable text.
async fn exec(pool: &sqlx::PgPool, sql: &'static str, args: &[Option<&str>]) {
    let query = args
        .iter()
        .fold(sqlx::query(sql), |query, arg| query.bind(*arg));
    query.execute(pool).await.unwrap();
}

/// Every column of the named rows, so "unchanged" means no write of any kind.
async fn snapshot(pool: &sqlx::PgPool, table: &str, column: &str, ids: &[&str]) -> String {
    let query = format!("SELECT jsonb_agg(to_jsonb(t) ORDER BY t.{column})::text FROM {table} t");
    let query = format!("{query} WHERE t.{column} = ANY($1)");
    let row = sqlx::query_scalar::<_, Option<String>>(sqlx::AssertSqlSafe(query)).bind(ids);
    row.fetch_one(pool).await.unwrap().unwrap_or_default()
}

/// One column of one row, read through [`snapshot`].
async fn field(pool: &sqlx::PgPool, table: &str, id: &str, column: &str) -> serde_json::Value {
    let id_column = if table == "sessions" {
        "session_key"
    } else {
        "id"
    };
    let rows = snapshot(pool, table, id_column, &[id]).await;
    serde_json::from_str::<serde_json::Value>(&rows).unwrap()[0][column].clone()
}

/// Seeds one row attached to `dispatch`. `legacy-null` is a legacy row with no stored
/// provider or identity; every other state carries the identity its hosted record names.
async fn seed_host_row(
    pool: &sqlx::PgPool,
    host: &str,
    name: &str,
    ch: &str,
    dispatch: &str,
) -> String {
    use crate::db::dispatched_sessions::hosted_execution::HostedState::*;
    use crate::db::dispatched_sessions::hosted_execution::test_support::*;
    let owner = owner(ch);
    let raw = match host {
        "pending" => Some(wire(&record(&owner, "n1", Pending))),
        "bound" => Some(wire(&record(&owner, "n1", Bound))),
        "retired" => Some(wire(&record(&owner, "n1", Retired))),
        "unknown" => Some(future_schema(&owner)),
        "json-null" => Some(serde_json::Value::Null),
        _ => None,
    };
    let marker = session_host::session_temp_path(name, "host_kind");
    match host {
        "herdr" | "zellij" => std::fs::write(marker, host).unwrap(),
        "marker-dir" => std::fs::create_dir_all(marker).unwrap(),
        _ => {}
    }
    let keyed = (host != "legacy-null").then_some(());
    let key = format!("{}:{name}", crate::services::platform::hostname_short());
    let raw = raw.map(|raw| raw.to_string());
    let sql = "INSERT INTO sessions (session_key, provider, status, last_heartbeat, identity_kind,
                                     discord_token_hash, channel_id, thread_channel_id,
                                     active_dispatch_id, claude_session_id, hosted_execution)
               VALUES ($1, $2, 'turn_active', NOW(), $3, $4, $5, $6, $7, 'selector', $8::jsonb)";
    let identity = [keyed.map(|_| "claude"), keyed.map(|_| "discord_channel")];
    let args = [
        Some(key.as_str()),
        identity[0],
        identity[1],
        keyed.map(|_| TOKEN),
    ];
    let args = [
        &args[..],
        &[keyed.map(|_| ch), Some(ch), Some(dispatch), raw.as_deref()],
    ];
    exec(pool, sql, &args.concat()).await;
    key
}

async fn seed_dispatch(pool: &sqlx::PgPool, dispatch: &str, card: Option<&str>) {
    let sql = "INSERT INTO task_dispatches (id, kanban_card_id, dispatch_type, status, title)
               VALUES ($1, $2, 'implementation', 'dispatched', 'host guard')";
    exec(pool, sql, &[Some(dispatch), card]).await;
}

/// Runs one force-kill entry the way its operator surface does: the force-kill route or the
/// queue's forced turn cancel, both with no runtime registry.
async fn force_kill_entry(
    state: &AppState,
    entry: &str,
    key: &str,
    ch: &str,
) -> (StatusCode, String) {
    if entry == "route" {
        let reason = "operator cleanup";
        let kill = crate::services::dispatched_sessions::force_kill_session(
            State(state.clone()),
            Default::default(),
            Path(key.to_string()),
            Json(super::ForceKillOptions {
                reason: Some(reason.into()),
            }),
            Default::default(),
        );
        let (status, Json(body)) = kill.await;
        return (status, body.to_string());
    }
    let forward = crate::services::session_forwarding::ForwardCallerContext::from(state);
    let headers = axum::http::HeaderMap::new();
    let cancel = state.queue_service();
    match cancel
        .cancel_turn(
            None::<&std::sync::Arc<crate::services::discord::health::HealthRegistry>>,
            ch,
            true,
            &headers,
            &forward,
            None,
        )
        .await
    {
        Ok(body) => (StatusCode::OK, body.to_string()),
        Err(error) => (error.status(), error.message().to_string()),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn force_kill_audits_the_resolved_target_and_verified_actor_once_pg() {
    use axum::body::Body;
    use tower::ServiceExt;
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let (_tmux, _path) = install_missing_tmux_probe();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    let mut state = pg_route_state(pool.clone(), None);
    for (index, authenticated) in [false, true].into_iter().enumerate() {
        let name = format!("AgentDesk-claude-audit-{index}");
        let channel = (864_600_000_000_000_100u64 + index as u64).to_string();
        seed_dispatch(&pool, &name, None).await;
        let key = seed_host_row(&pool, "legacy-null", &name, &channel, &name).await;
        Arc::make_mut(&mut state.config).server.auth_token =
            authenticated.then(|| "fixture-bearer".into());
        let app =
            crate::server::routes::compose_api_router(state.clone()).with_state(state.clone());
        for (target, expected) in [
            ("missing:absent", StatusCode::NOT_FOUND),
            (key.as_str(), StatusCode::OK),
        ] {
            let mut request = axum::http::Request::post(format!("/sessions/{target}/force-kill"))
                .header("content-type", "application/json")
                .header("X-Agent-Id", "unverified-claim");
            if authenticated {
                request = request.header("authorization", "Bearer fixture-bearer");
            }
            let response = app
                .clone()
                .oneshot(
                    request
                        .body(Body::from(r#"{"reason":"private operator note"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        let mut detail =
            serde_json::json!({"session_key":key,"channel_id":channel,"outcome":"completed"});
        let actor = if authenticated {
            "api:server-admin"
        } else {
            detail["auth_strength"] = serde_json::json!("none");
            "api:unauthenticated"
        };
        let rows: Vec<(String,String,String,serde_json::Value)> = sqlx::query_as("SELECT entity_type, entity_id, actor, detail FROM audit_logs WHERE action='force_kill' ORDER BY id").fetch_all(&pool).await.unwrap();
        assert_eq!(rows.len(), index + 1);
        assert_eq!(rows[index], ("session".into(), key, actor.into(), detail));
    }
    let name = "AgentDesk-claude-audit-partial";
    let channel = "864600000000000102";
    seed_dispatch(&pool, name, None).await;
    let key = seed_host_row(&pool, "legacy-null", name, channel, name).await;
    sqlx::query("ALTER TABLE sessions ADD CHECK (status <> 'disconnected') NOT VALID")
        .execute(&pool)
        .await
        .unwrap();
    let (_fake, _stub) = install_tmux_probe(
        "[ \"$1\" = -u ] && shift\ncase \"$1\" in has-session|kill-session) exit 0;; *) exit 1;; esac",
    );
    let (status, _) = force_kill_entry(&state, "route", &key, channel).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_logs WHERE action='force_kill' AND entity_id=$1",
    )
    .bind(key)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(count, 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn force_kill_without_runtime_keys_refuses_unconfirmed_hosts_pg() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _root_guard = set("AGENTDESK_ROOT_DIR", runtime_root.path());
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let state = pg_route_state(pool.clone(), None);
    let conditions = [LiveServer, MissingBinary, NoServerSocket];
    for (round, condition) in conditions.into_iter().enumerate() {
        let tmux = TmuxEnv::install(condition);
        for entry in ["route", "queue"] {
            let at = |n: &str| format!("{entry}-{round}-{n}");
            let name = |n: &str| format!("AgentDesk-claude-{}", at(n));
            let offset = 6_510_000 + round * 1_000 + if entry == "route" { 0 } else { 500 };
            let channel = |index: usize| (offset + index).to_string();
            // Positive control: a legacy row with no stored provider is still killed and settled.
            let (legacy, ch, dispatch) = (name("legacy"), channel(99), at("legacy"));
            seed_dispatch(&pool, &dispatch, None).await;
            tmux.start(&legacy);
            let key = seed_host_row(&pool, "legacy-null", &legacy, &ch, &dispatch).await;
            let (status, body) = force_kill_entry(&state, entry, &key, &ch).await;
            assert_eq!(status, StatusCode::OK, "{condition:?} {entry}: {body}");
            let session = field(&pool, "sessions", &key, "status").await;
            assert_eq!(session, "disconnected", "{condition:?} {entry}");
            assert!(
                !tmux.alive(&legacy),
                "{condition:?} {entry}: legacy tmux is killed"
            );
            let _ = tmux.take_calls();

            for (index, host) in NON_LEGACY.into_iter().enumerate() {
                let (ch, dispatch) = (channel(index), at(host));
                seed_dispatch(&pool, &dispatch, None).await;
                tmux.start(&name(host));
                let key = seed_host_row(&pool, host, &name(host), &ch, &dispatch).await;
                let rows = || async {
                    let session = snapshot(&pool, "sessions", "session_key", &[&key]).await;
                    (
                        session,
                        snapshot(&pool, "task_dispatches", "id", &[&dispatch]).await,
                    )
                };
                let before = rows().await;
                let (status, body) = force_kill_entry(&state, entry, &key, &ch).await;
                let refused = status == StatusCode::CONFLICT
                    && body.contains("session host is not legacy tmux");
                assert!(refused, "{condition:?} {entry} {host}: {status} {body}");
                assert_eq!(
                    rows().await,
                    before,
                    "{condition:?} {entry} {host}: nothing changes"
                );
                assert!(
                    !tmux.live || tmux.alive(&name(host)),
                    "{entry} {host}: tmux survives"
                );
            }
            assert_eq!(
                tmux.take_calls(),
                [""; 0],
                "{condition:?} {entry}: no tmux call"
            );
        }

        // A row-keyed kill whose row is gone is not legacy evidence either.
        let missing = format!("AgentDesk-claude-missing-{round}");
        tmux.start(&missing);
        let key = format!("{}:{missing}", crate::services::platform::hostname_short());
        let target = crate::services::turn_lifecycle::TurnLifecycleTarget {
            provider: Some(crate::services::provider::ProviderKind::Claude),
            channel_id: None,
            tmux_name: missing.clone(),
        };
        let (pool, session_key, stored_provider) = (&pool, key.as_str(), Some("claude"));
        let row = crate::services::turn_lifecycle::ForceKillRow {
            pool,
            session_key,
            stored_provider,
        };
        let kill = crate::services::turn_lifecycle::force_kill_turn_for_row;
        let registry = None::<&crate::services::discord::health::HealthRegistry>;
        let lifecycle = kill(registry, &target, row, "operator cleanup", "force_kill_api").await;
        assert!(
            lifecycle.host_guard_kept(),
            "{condition:?}: a missing row is kept"
        );
        assert!(
            !tmux.live || tmux.alive(&missing),
            "the session of a missing row survives"
        );
        assert_eq!(tmux.take_calls(), [""; 0], "{condition:?}: no tmux call");
    }
    assert_row_keyed_force_kill_order(&pool).await;
    pool.close().await;
    pg_db.drop().await;
}

async fn assert_row_keyed_force_kill_order(pool: &sqlx::PgPool) {
    use crate::services::discord::health::HealthRegistry;
    use crate::services::provider::ProviderKind;
    use crate::services::turn_lifecycle::{
        ForceKillRow, TurnLifecycleTarget, force_kill_turn_for_row,
    };
    use poise::serenity_prelude::ChannelId;

    let channel = ChannelId::new(6_513_900);
    let other = ChannelId::new(channel.get() + 1);
    let name = "AgentDesk-claude-row-keyed-stop-order";
    let shared = host_runtime::shared_on(pool).await;
    let key = host::channel_key(&shared, name);
    host::seed(pool, &key, name, channel.get(), host::Stored::Legacy).await;
    host::busy_turn(&shared, channel, name).await;
    host::busy_turn(&shared, other, name).await;
    let inflight = host::inflight_needing_backfill(channel);
    let other_inflight = host::inflight_needing_backfill(other);

    let marker = session_host::session_temp_path(name, "generation");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(&marker, "wrapper generation").unwrap();
    let generation =
        crate::services::tmux_common::spawn_markers::read_generation_file_mtime_ns(name);
    assert!(generation > 0);
    let quote = crate::services::process::shell_escape;
    let body = format!(
        "[ \"$1\" = -u ] && shift\ncase \"$1\" in\n\
         has-session) exit 0 ;;\nkill-session) [ -f {} ] && rm {} ;;\n*) exit 1 ;;\nesac",
        quote(inflight.to_str().unwrap()),
        quote(&marker),
    );
    let (_probe, _path) = install_tmux_probe(&body);
    let target = TurnLifecycleTarget {
        provider: Some(ProviderKind::Claude),
        channel_id: Some(channel),
        tmux_name: name.to_string(),
    };
    let row = ForceKillRow {
        pool,
        session_key: &key,
        stored_provider: Some("claude"),
    };
    let result = force_kill_turn_for_row::<Arc<HealthRegistry>>(
        None,
        &target,
        row,
        "operator cleanup",
        "force_kill_api",
    )
    .await;

    assert!(
        result.tmux_killed,
        "the inflight row existed when tmux was killed"
    );
    assert!(
        !std::path::Path::new(&marker).exists(),
        "the kill removed the marker"
    );
    assert_eq!(host::stop_generation(channel), Some(generation));
    assert!(result.inflight_cleared);
    assert!(!inflight.exists());
    assert!(
        other_inflight.exists(),
        "the other channel shares only the name"
    );
}

/// A nameless force-kill whose inflight row names a session the guard refuses: the name
/// lookup must not save that row (its finalizer backfill) before the guard keeps the turn.
#[tokio::test(flavor = "current_thread")]
async fn nameless_force_kill_refused_by_its_inflight_name_writes_nothing_pg() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _root_guard = set("AGENTDESK_ROOT_DIR", runtime_root.path());
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let (shared, registry) = host_runtime::runtime(&pool).await;
    for (round, condition) in [LiveServer, MissingBinary, NoServerSocket]
        .into_iter()
        .enumerate()
    {
        let tmux = TmuxEnv::install(condition);
        let channel =
            poise::serenity_prelude::ChannelId::new(1_479_671_300_169_000_000 + round as u64);
        let name = format!("AgentDesk-claude-backfill-{round}");
        let key = host::channel_key(&shared, &name);
        host::seed(&pool, &key, &name, channel.get(), host::Stored::Hosted).await;
        tmux.start(&name);
        let token = host::busy_turn(&shared, channel, &name).await;
        let path = host::inflight_needing_backfill(channel);
        let before = (
            std::fs::read(&path).unwrap(),
            snapshot(&pool, "sessions", "session_key", &[&key]).await,
        );
        let target = crate::services::turn_lifecycle::TurnLifecycleTarget {
            provider: Some(crate::services::provider::ProviderKind::Claude),
            channel_id: Some(channel),
            tmux_name: String::new(),
        };
        let kill = crate::services::turn_lifecycle::force_kill_turn;
        let lifecycle = kill(
            Some(&registry),
            &target,
            "operator cleanup",
            "force_kill_api",
        )
        .await;
        assert!(lifecycle.host_guard_kept(), "{condition:?}");
        let after = (
            std::fs::read(&path).unwrap(),
            snapshot(&pool, "sessions", "session_key", &[&key]).await,
        );
        assert!(
            after == before,
            "{condition:?}: the inflight row and session row are untouched"
        );
        assert!(
            host::turn_kept(&shared, channel, &token).await,
            "{condition:?}: the turn is kept"
        );
        assert!(!host::stop_recorded(channel), "{condition:?}: no tombstone");
        assert!(
            !tmux.live || tmux.alive(&name),
            "{condition:?}: tmux survives"
        );
        assert_eq!(tmux.take_calls(), [""; 0], "{condition:?}: no tmux call");
    }
    pool.close().await;
    pg_db.drop().await;
}

/// `/resume` of a legacy row whose teardown the runtime keeps, or on a Herdr-configured channel,
/// refuses before the durable rebind; once a runtime takes the channel the same row resumes.
#[test]
fn resume_refuses_a_session_whose_teardown_the_runtime_keeps_pg() {
    use crate::services::discord::health::resume_ports;
    use crate::services::provider::ProviderKind;
    use crate::services::session_resume::{
        ResumePreviousOptions, ResumeRebindError, catalog::scope_claude_home_for_tests,
        perform_resume_rebind,
    };
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _root_guard = set("AGENTDESK_ROOT_DIR", runtime_root.path());
    crate::services::tui_prompt_dedupe::run_serial_test(async {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
        let (shared, registry) = host_runtime::runtime(&pool).await;
        let (old_cwd, target_cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let target = |sid: String| {
            let home = resume_transcript_home(target_cwd.path(), &sid);
            let opts = ResumePreviousOptions {
                session_id: Some(sid.clone()),
                cwd: Some(target_cwd.path().to_str().unwrap().to_string()),
            };
            (sid, home, opts)
        };
        let (_, claude_home, opts) = target("99999999-9999-9999-9999-999999999999".into());
        for (round, condition) in [LiveServer, MissingBinary, NoServerSocket]
            .into_iter()
            .enumerate()
        {
            let (target_sid, claude_home, opts) =
                target(format!("99999999-9999-9999-9999-99999999999{round}"));
            let tmux = TmuxEnv::install(condition);
            for taken in [false, true] {
                host::allow_channels(&shared, if taken { &[] } else { &[1] }).await;
                let name = format!("AgentDesk-claude-resume-verdict-{round}-{taken}");
                let channel = 1_479_671_300_503_000_000 + round as u64 * 10 + u64::from(taken);
                let channel = poise::serenity_prelude::ChannelId::new(channel);
                let key = host::channel_key(&shared, &name);
                let sql =
                    "INSERT INTO sessions (session_key, provider, status, cwd, claude_session_id,
                                                 raw_provider_session_id, last_heartbeat)
                           VALUES ($1, 'claude', 'idle', $2, 'old-sid', 'old-sid', NOW())";
                let cwd = old_cwd.path().to_str();
                exec(&pool, sql, &[Some(key.as_str()), cwd]).await;
                tmux.start(&name);
                let before = snapshot(&pool, "sessions", "session_key", &[&key]).await;
                assert_eq!(
                    registry
                        .shared_for_provider_on_channel(&ProviderKind::Claude, channel)
                        .await
                        .is_some(),
                    taken,
                    "{condition:?}: runtime handle availability"
                );
                let resume = perform_resume_rebind(
                    &pool,
                    resume_ports(Some(&registry)),
                    &key,
                    Some(ProviderKind::Claude),
                    Some(channel),
                    &name,
                    &opts,
                );
                let resumed =
                    scope_claude_home_for_tests(claude_home.path().to_path_buf(), resume).await;
                if taken {
                    resumed.expect("a teardown the runtime admits resumes");
                    let sid = field(&pool, "sessions", &key, "claude_session_id").await;
                    assert_eq!(
                        sid,
                        target_sid.as_str(),
                        "{condition:?}: the row is rebound"
                    );
                    assert!(
                        !tmux.alive(&name),
                        "{condition:?}: the old tmux is torn down"
                    );
                    let _ = tmux.take_calls();
                    continue;
                }
                let refused = matches!(&resumed, Err(ResumeRebindError::HostUnsupported(reason))
                    if reason.contains("teardown is kept"));
                assert!(refused, "{condition:?}: {resumed:?}");
                let after = snapshot(&pool, "sessions", "session_key", &[&key]).await;
                assert_eq!(after, before, "{condition:?}: no durable rebind");
                assert!(
                    !tmux.live || tmux.alive(&name),
                    "{condition:?}: tmux survives"
                );
                assert_eq!(tmux.take_calls(), [""; 0], "{condition:?}: no tmux call");
            }
        }

        // A Herdr-configured channel refuses even where a runtime would admit the teardown.
        let tmux = TmuxEnv::install(LiveServer);
        host::allow_channels(&shared, &[]).await;
        let name = "AgentDesk-claude-resume-verdict-herdr";
        let channel = poise::serenity_prelude::ChannelId::new(1_479_671_300_586_000_000);
        let key = host::channel_key(&shared, name);
        let sql = "INSERT INTO sessions (session_key, provider, status, cwd, claude_session_id,
                                         raw_provider_session_id, last_heartbeat)
                   VALUES ($1, 'claude', 'idle', $2, 'old-sid', 'old-sid', NOW())";
        exec(&pool, sql, &[Some(key.as_str()), old_cwd.path().to_str()]).await;
        tmux.start(name);
        let before = snapshot(&pool, "sessions", "session_key", &[&key]).await;
        let configured = [(channel.get(), "mac-mini")];
        let _hosts = crate::config::session_hosts::force_for_test(Some("mac-mini"), &configured);
        let resume = perform_resume_rebind(
            &pool,
            resume_ports(Some(&registry)),
            &key,
            Some(ProviderKind::Claude),
            Some(channel),
            name,
            &opts,
        );
        let resumed = scope_claude_home_for_tests(claude_home.path().to_path_buf(), resume).await;
        let after = snapshot(&pool, "sessions", "session_key", &[&key]).await;
        assert_eq!(after, before, "configured: no durable rebind");
        assert!(tmux.alive(name), "configured: tmux survives");
        assert_eq!(tmux.take_calls(), [""; 0], "configured: no tmux call");
        let refused = matches!(&resumed, Err(ResumeRebindError::HostUnsupported(reason))
            if reason.contains("Herdr"));
        assert!(refused, "configured: {resumed:?}");
        pool.close().await;
        pg_db.drop().await;
    });
}

/// What keeps a caller's session `A` from a kill: the runtime runs a Herdr `B` or another legacy
/// `B`, the channel's row is a Herdr record for `B`, or `A`'s own row is a Herdr record.
#[derive(Clone, Copy, Debug)]
enum Moved {
    Hosted,
    Foreign,
    ChannelRow,
    OwnRow,
}

/// Starts the runtime's side of `moved` on `channel` beside the caller's `name`, with a turn
/// when `busy`; returns `B`, whose tmux runs in every shape.
async fn run_other(
    pool: &sqlx::PgPool,
    tmux: &TmuxEnv,
    shared: &crate::services::discord::SharedData,
    (channel, busy): (poise::serenity_prelude::ChannelId, bool),
    name: &str,
    moved: Moved,
) -> String {
    let other = format!("{name}-b");
    let (running, hosted) = match moved {
        Moved::Hosted => (other.as_str(), Some(other.as_str())),
        Moved::Foreign => (other.as_str(), None),
        Moved::ChannelRow => (name, Some(other.as_str())),
        Moved::OwnRow => (name, None),
    };
    tmux.start(&other);
    host::running_session(shared, pool, channel, running, busy, hosted).await;
    other
}

/// What a refused teardown must leave alone: the named rows, `B`'s row and the runtime.
async fn untouched(
    pool: &sqlx::PgPool,
    shared: &crate::services::discord::SharedData,
    channel: poise::serenity_prelude::ChannelId,
    other: &str,
    rows: &[(&str, &str, &str)],
) -> Vec<String> {
    let other_key = host::channel_key(shared, other);
    let mut seen = vec![snapshot(pool, "sessions", "session_key", &[&other_key]).await];
    for (table, column, id) in rows {
        seen.push(snapshot(pool, table, column, &[id]).await);
    }
    seen.push(host::runtime_state(shared, channel).await);
    seen
}

/// The A/B shapes under each tmux condition: a refused teardown changes no row, mailbox,
/// counter, watcher, provider session or inflight byte, records no stop and calls no tmux.
fn assert_refused_untouched(
    tmux: &TmuxEnv,
    case: &str,
    names: [&str; 2],
    channel: poise::serenity_prelude::ChannelId,
    before: Vec<String>,
    after: Vec<String>,
) {
    assert_eq!(after, before, "{case}: nothing changes");
    assert!(!host::stop_recorded(channel), "{case}: no stop is recorded");
    let alive = names.iter().all(|name| tmux.alive(name));
    assert!(!tmux.live || alive, "{case}: every tmux survives");
    assert_eq!(tmux.take_calls(), [""; 0], "{case}: no tmux call");
}

/// `/resume` of a legacy row whose channel's runtime runs another session refuses before the
/// durable rebind and touches neither session.
#[test]
fn resume_refuses_a_session_whose_runtime_runs_another_session_pg() {
    use crate::services::discord::health::resume_ports;
    use crate::services::session_resume::{
        ResumePreviousOptions, ResumeRebindError, catalog::scope_claude_home_for_tests,
        perform_resume_rebind,
    };
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _root_guard = set("AGENTDESK_ROOT_DIR", runtime_root.path());
    crate::services::tui_prompt_dedupe::run_serial_test(async {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
        let (shared, registry) = host_runtime::runtime(&pool).await;
        let (old_cwd, target_cwd) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let opts = ResumePreviousOptions {
            session_id: Some("99999999-9999-9999-9999-999999999999".to_string()),
            cwd: Some(target_cwd.path().to_str().unwrap().to_string()),
        };
        let claude_home =
            resume_transcript_home(target_cwd.path(), opts.session_id.as_deref().unwrap());
        let host_name = crate::services::platform::hostname_short();
        for (round, condition) in [LiveServer, MissingBinary, NoServerSocket]
            .into_iter()
            .enumerate()
        {
            let tmux = TmuxEnv::install(condition);
            for (index, moved) in [Moved::Hosted, Moved::Foreign, Moved::ChannelRow]
                .into_iter()
                .enumerate()
            {
                let name = format!("AgentDesk-claude-resume-ab-{round}-{index}");
                let channel = 1_479_671_300_670_000_000 + (round * 10 + index) as u64;
                let channel = poise::serenity_prelude::ChannelId::new(channel);
                let key = format!("{host_name}:{name}");
                let sql =
                    "INSERT INTO sessions (session_key, provider, status, cwd, claude_session_id,
                                                 raw_provider_session_id, last_heartbeat)
                           VALUES ($1, 'claude', 'idle', $2, 'old-sid', 'old-sid', NOW())";
                exec(&pool, sql, &[Some(key.as_str()), old_cwd.path().to_str()]).await;
                tmux.start(&name);
                let other = run_other(&pool, &tmux, &shared, (channel, false), &name, moved).await;
                let rows = [("sessions", "session_key", key.as_str())];
                let before = untouched(&pool, &shared, channel, &other, &rows).await;
                let claude = Some(crate::services::provider::ProviderKind::Claude);
                let resume = perform_resume_rebind(
                    &pool,
                    resume_ports(Some(&registry)),
                    &key,
                    claude,
                    Some(channel),
                    &name,
                    &opts,
                );
                let resumed =
                    scope_claude_home_for_tests(claude_home.path().to_path_buf(), resume).await;
                let case = format!("{condition:?} {moved:?}");
                let refused = matches!(&resumed, Err(ResumeRebindError::HostUnsupported(reason))
                    if reason.contains("teardown is kept"));
                assert!(refused, "{case}: {resumed:?}");
                let after = untouched(&pool, &shared, channel, &other, &rows).await;
                assert_refused_untouched(&tmux, &case, [&name, &other], channel, before, after);
            }
        }
        pool.close().await;
        pg_db.drop().await;
    });
}

/// A force-kill of a legacy row with no thread channel acts on that row only: a runtime whose
/// channel session carries the same tmux name under a Herdr row keeps its turn and watcher.
#[tokio::test(flavor = "current_thread")]
async fn force_kill_of_a_channelless_row_leaves_a_runtime_holding_its_name_pg() {
    let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let runtime_root = tempfile::TempDir::new().expect("runtime root");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _root_guard = set("AGENTDESK_ROOT_DIR", runtime_root.path());
    let pg_db = TestPostgresDb::create().await;
    let pool = pg_db.connect_and_migrate_with_max_connections(4).await;
    let mut state = pg_route_state(pool.clone(), None);
    let (shared, registry) = host_runtime::runtime(&pool).await;
    state.health_registry = Some(registry);
    let host_name = crate::services::platform::hostname_short();
    for (round, condition) in [LiveServer, MissingBinary, NoServerSocket]
        .into_iter()
        .enumerate()
    {
        let tmux = TmuxEnv::install(condition);
        let name = format!("AgentDesk-claude-p4r-nochannel-{round}");
        let key = format!("{host_name}:{name}");
        let sql = "INSERT INTO sessions (session_key, provider, status, last_heartbeat)
                   VALUES ($1, 'claude', 'turn_active', NOW())";
        exec(&pool, sql, &[Some(key.as_str())]).await;
        let channel = 1_479_671_300_753_000_000 + round as u64;
        let channel = poise::serenity_prelude::ChannelId::new(channel);
        host::running_session(&shared, &pool, channel, &name, true, Some(&name)).await;
        let before = untouched(&pool, &shared, channel, &name, &[]).await;
        let kill = crate::services::dispatched_sessions::force_kill_session(
            State(state.clone()),
            Default::default(),
            Path(key.to_string()),
            Json(super::ForceKillOptions {
                reason: Some("operator".into()),
            }),
            Default::default(),
        );
        let (status, Json(body)) = kill.await;
        let case = format!("{condition:?}: {status} {body}");
        let after = untouched(&pool, &shared, channel, &name, &[]).await;
        assert_eq!(
            after, before,
            "{case}: the runtime holding the name is untouched"
        );
        assert!(
            !host::stop_recorded(channel),
            "{case}: no stop on its channel"
        );
        let calls = tmux.take_calls();
        let killed = calls.iter().any(|call| call.starts_with("kill-session"));
        assert!(!killed, "{case}: no tmux kill {calls:?}");
    }
    pool.close().await;
    pg_db.drop().await;
}

/// A late active hook the retired-row fence skips answers success without touching the row or
/// running the status-change hook; a turn start under a new nonce still does both.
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
        let _registry = rig.registry_as_on_this_thread(
            EXTERNAL_NODE,
            "herdr.default",
            std::path::Path::new("/adk/herdr.sock"),
            "agentdesk",
        );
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
        record.location.as_mut().unwrap().pane_id =
            session_host::herdr_socket_rig_tests::PANE.into();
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
        session_host::herdr_endpoints()
            .probe_external(None, target, "probe")
            .map(|(_, session)| session.provider_session_id)
    }
}

#[test]
fn an_external_claude_is_named_only_by_its_own_process() {
    use crate::services::claude_tui::transcript_tail::claude_transcript_path;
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

    external.run(Ok(outside.clone()), &["claude", "--session-id", OTHER]);
    assert_eq!(
        pane(),
        Err(ProbeRefusal::TranscriptUnproven),
        "a record of the pid's earlier process"
    );
    external.run(Ok(outside.clone()), &["claude"]);
    record(900_000);
    assert_eq!(
        pane(),
        Err(ProbeRefusal::TranscriptUnproven),
        "a record older than the process"
    );
    std::fs::remove_file(&active).unwrap();
    assert_eq!(pane(), Err(ProbeRefusal::TranscriptUnproven));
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
    assert_eq!(pane(), Err(ProbeRefusal::TranscriptUnproven));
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
            target.pin(HerdrMutation::Cancel).unwrap();
            std::fs::remove_file(active).unwrap();
            assert!(
                matches!(read().await, Err(error) if error.temporary),
                "nothing names the conversation the process runs"
            );
            assert!(target.pin(HerdrMutation::Cancel).is_err());

            ExternalPane::talks_in(&root, "82650000-0000-4000-8000-000000000072");
            assert!(
                matches!(read().await, Ok(Some(_))),
                "its output still drains"
            );
            assert!(
                target.pin(HerdrMutation::Cancel).is_err(),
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
        custody, output::tests::payload, plan::retire_external,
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
    let stage = |message: &'static str| {
        let (pool, thread) = (pool.clone(), thread.clone());
        async move {
            let input = payload(&thread, message, EXTERNAL_NODE);
            let request = custody::StageRequest {
                payload: &input,
                home_revision: 0,
                wait_generation: Some(1),
                grace_seconds: 0,
            };
            custody::stage(&pool, request).await
        }
    };
    let kept = || {
        sqlx::query_as::<_, (i64, i64)>(
            "SELECT count(*) FILTER (WHERE routing_state = 'held'),
                    count(*) FILTER (WHERE user_msg_id = '90002')
             FROM intake_outbox WHERE channel_id = $1",
        )
        .bind(&thread)
        .fetch_one(&pool)
    };

    stage("90001").await.unwrap();
    assert_eq!(kept().await.unwrap(), (1, 0), "a bound thread takes input");
    let observed = load_external_by_thread_pg(&pool, &thread)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retire_external(&pool, &observed, NONCE_P, "unbound").await,
        Ok(true)
    );
    assert!(stage("90002").await.is_err());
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
    use crate::db::dispatched_sessions::rebind_session_provider_by_id_pg;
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

                let sid = uuid::Uuid::new_v4().to_string();
                let record = codex(826_530 + round, &sid);
                let resumed: i64 = sqlx::query_scalar(
                    "INSERT INTO sessions (session_key, provider, status, channel_id)
                     VALUES ($1, 'codex', 'idle', $2) RETURNING id",
                )
                .bind(format!("codex-resume-{round}"))
                .bind((826_550 + round).to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
                let spelled = sid.to_uppercase();
                let provider = Some(&crate::services::provider::ProviderKind::Codex);
                let (won, resumed) = tokio::join!(
                    adopt(&record),
                    rebind_session_provider_by_id_pg(&pool, resumed, "/work", &spelled, provider),
                );
                assert_ne!(won.is_ok(), resumed.unwrap().is_some(), "{won:?}");
            }
            pool.close().await;
            db.drop().await;
        });
}
