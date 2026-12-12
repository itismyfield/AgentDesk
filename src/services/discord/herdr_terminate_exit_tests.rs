//! A process ending right after its close keeps the row's nonce and hold for a restarted process
//! to retire; a clear after a Herdr restart left only another shell retires without a close.

use std::io::Write;
use std::time::Duration;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::ChannelId;
use crate::services::discord::herdr_terminate::{
    OperatorTerminate, TerminationResult, terminate_registered_herdr, test_turn,
};
use crate::services::discord::krx_session_host_test_host::herdr_termination_rig as herdr;

const CHANNEL: u64 = 5_340_212;
const PHASE: &str = "ADK_HERDR_TERMINATE_EXIT_PHASE";
const DATABASE: &str = "ADK_HERDR_TERMINATE_EXIT_DATABASE";
const WITNESS: &str = "R11_EXIT_AFTER_CLOSE";

fn current_thread(rig: &herdr::P11TerminationRig) -> tokio::runtime::Runtime {
    rig.thread_installer()();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap()
}

#[test]
fn act_terminate_process_exit_after_close_recovers_pg() {
    if herdr::is_child() {
        return child(&std::env::var(PHASE).unwrap());
    }
    let path = concat!(
        module_path!(),
        "::act_terminate_process_exit_after_close_recovers_pg"
    );
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let run = |phase: &str| {
                let home = tempfile::tempdir().unwrap();
                let output = herdr::child_command(path, CHANNEL, home.path())
                    .env(PHASE, phase)
                    .env(DATABASE, &db.database_url)
                    .env("AGENTDESK_ROOT_DIR", root.path())
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                (output.status, stdout, stderr)
            };
            let (status, stdout, stderr) = run("close");
            assert!(status.success(), "{status}\n{stdout}\n{stderr}");
            assert!(
                stdout
                    .lines()
                    .any(|line| line == format!("{WITNESS} closes=1")),
                "{stdout}\n{stderr}"
            );
            assert!(
                !stdout.contains("test result:"),
                "the child ended through exit(0), not the harness: {stdout}"
            );
            let key = stdout
                .lines()
                .find_map(|line| line.split_once("R11_SESSION_KEY ").map(|(_, key)| key))
                .expect("the child names its row")
                .to_string();
            let bound = (herdr::HostedState::Bound, herdr::EXECUTION.to_string());
            assert_eq!(herdr::row(&pool, &key).await, Some(bound), "no CAS ran");
            assert!(herdr::held(), "the hold outlives the process");

            let (status, stdout, stderr) = run("rerun");
            assert!(
                status.success()
                    && stdout.lines().any(|line| line.starts_with(
                        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; "
                    )),
                "{status}\n{stdout}\n{stderr}"
            );
            let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
            assert_eq!(herdr::row(&pool, &key).await, Some(retired));
            assert!(!herdr::held());
            eprintln!(
                "R11_OBSERVED {}",
                stdout
                    .lines()
                    .find_map(|line| line.split_once("R11_OBSERVED ").map(|(_, seen)| seen))
                    .unwrap_or("none")
            );
            pool.close().await;
            db.drop().await;
        });
}

/// One process of the scenario: `close` starts the run and exits once its close is at Herdr;
/// `rerun` is the restarted process running the same request again.
fn child(phase: &str) {
    let rig = herdr::P11TerminationRig::boot(CHANNEL);
    current_thread(&rig).block_on(async {
        let url = std::env::var(DATABASE).unwrap();
        let pool = crate::db::postgres::connect_test_pool_with_max_connections(&url, "exit", 4)
            .await
            .unwrap();
        let (shared, registry) =
            crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
        let key = format!(
            "claude/{}/{}:AgentDesk-claude-exit",
            shared.token_hash,
            herdr::NODE
        );
        let request = || OperatorTerminate {
            session_key: key.clone(),
            execution_nonce: herdr::EXECUTION.into(),
        };
        let channel = ChannelId::new(CHANNEL);
        if phase == "close" {
            let switches = rig
                .bind(&pool, &shared.token_hash, &key, herdr::HostedState::Bound)
                .await;
            std::mem::forget(switches);
            test_turn::start(&shared, channel, 51, "turn-a").await;
            let mut hold = rig.hold_next_write();
            let (registry, pool, request) = (registry.clone(), pool.clone(), request());
            tokio::spawn(async move {
                terminate_registered_herdr(registry.as_ref(), pool, request, "operator test".into()).await
            });
            tokio::time::timeout(Duration::from_secs(10), &mut hold.reached)
                .await
                .expect("the close reached Herdr")
                .unwrap();
            println!("R11_SESSION_KEY {key}");
            println!("{WITNESS} closes={}", rig.writes().len());
            std::io::stdout().flush().unwrap();
            // The SIGTERM handler's own call: nothing after the close runs in this process.
            std::process::exit(0);
        }
        // The same Herdr serves the restarted process at this rig's socket; the pane is gone.
        let socket = rig.record(&shared.token_hash, &key).location.unwrap().socket_addr;
        sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{location,socket_addr}', to_jsonb($2::text)) WHERE session_key = $1")
            .bind(&key).bind(socket).execute(&pool).await.unwrap();
        let mut live = crate::config_live_reload::current()
            .map(|config| (*config).clone())
            .unwrap_or_default();
        live.runtime.herdr_terminate_enabled = Some(true);
        crate::config_live_reload::install(live);
        let _gone = rig.hide_panes();
        let result = terminate_registered_herdr(registry.as_ref(), pool.clone(), request(), "rerun".into());
        assert_eq!(result.await, TerminationResult::Retired);
        assert_eq!(rig.writes(), Vec::new(), "an ended pane is never closed again");
        println!("R11_OBSERVED inflight={:?}", test_turn::inflight(channel));
        pool.close().await;
    });
}

const RESTORED_CHANNEL: u64 = 5_340_213;

// A restarted Herdr restored the pane as another shell alone and both recorded processes are
// gone: the user's clear closes nothing, retires the execution and releases its hold.
#[test]
fn clear_root_replaced_retires_without_close_pg() {
    use crate::services::discord::commands::control::clear_channel_session_state;
    let path = concat!(
        module_path!(),
        "::clear_root_replaced_retires_without_close_pg"
    );
    if !herdr::in_child(path, RESTORED_CHANNEL) {
        return;
    }
    let rig = herdr::P11TerminationRig::boot(RESTORED_CHANNEL);
    let install = rig.thread_installer();
    install();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .on_thread_start(install)
        .build()
        .unwrap();
    runtime.block_on(async {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let provider = crate::services::provider::ProviderKind::Claude;
        let channel = ChannelId::new(RESTORED_CHANNEL);
        crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "p11-clear").await;
        let key = crate::services::discord::adk_session::build_adk_session_key;
        let key = key(&shared, channel, &provider, None).await.unwrap();
        let bound = herdr::HostedState::Bound;
        let _switches = rig.bind(&pool, &shared.token_hash, &key, bound).await;
        let root = crate::config::runtime_root().unwrap().display().to_string();
        sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{owner,runtime_root}', to_jsonb($2::text)), '{source_ref,runtime_root}', to_jsonb($2::text)) WHERE session_key = $1")
            .bind(&key).bind(root).execute(&pool).await.unwrap();
        rig.restore_shell();

        let http = std::sync::Arc::new(poise::serenity_prelude::Http::new(""));

        let clear =
            clear_channel_session_state(&http, &shared, &provider, channel, "/clear");
        let reply = clear.await.expect("a clear always commits").reply();

        let cleared = crate::services::discord::commands::SESSION_CLEARED_RESPONSE;
        assert_eq!(reply, format!("{cleared}\n대기 메시지 0건을 비웠어요."));
        assert!(rig.writes().is_empty(), "the restored shell is not closed");
        let retired = (herdr::HostedState::Retired, herdr::EXECUTION.to_string());
        assert_eq!(herdr::row(&pool, &key).await, Some(retired));
        assert!(!herdr::held(), "the execution's hold is released");
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn terminate_dedupe_mirror_drops_only_the_proven_execution_pg() {
    use crate::server::routes::herdr_terminate_test_app;
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::herdr_terminate::probe_after_settlement;
    use crate::services::discord::herdr_terminate::route_tests::{JSON, LOOPBACK, body, post};
    use crate::services::discord::tui_prompt_relay::poll_claude_owner_for_test;
    use crate::services::session_host::session_temp_path;
    use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding, binding_events};

    const LOGICAL: &str = "AgentDesk-claude-retire-mirror";
    const NEXT: &str = "next-execution";
    if !herdr::is_child() {
        let path = concat!(
            module_path!(),
            "::terminate_dedupe_mirror_drops_only_the_proven_execution_pg"
        );
        for phase in ["retired", "successor", "unproven"] {
            let home = tempfile::tempdir().unwrap();
            let output = herdr::child_command(path, CHANNEL, home.path())
                .env(PHASE, phase)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{phase}: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    }
    let phase = std::env::var(PHASE).unwrap();
    let rig = herdr::P11TerminationRig::boot(CHANNEL);
    let root = crate::config::TestRuntimeRootGuard::new();
    let events = root.path().to_owned();
    let install = rig.thread_installer();
    let setup = move || {
        install();
        binding_events::set_test_root(Some(&events));
    };
    setup();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(setup)
        .build()
        .unwrap()
        .block_on(async {
            let (db, pool) = crate::services::discord::host_defer_gate::tests::postgres().await;
            let (shared, registry) =
                crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
            let key = format!("claude/{}/{}:{LOGICAL}", shared.token_hash, herdr::NODE);
            let _switches = rig
                .bind(&pool, &shared.token_hash, &key, herdr::HostedState::Bound)
                .await;
            let binding = |session: &str| {
                let path = root.path().join(format!("{session}.jsonl"));
                std::fs::write(&path, b"").unwrap();
                TuiRuntimeBinding {
                    runtime_kind: RuntimeHandoffKind::ClaudeTui,
                    output_path: path.display().to_string(),
                    session_id: Some(session.into()),
                    relay_output_path: None,
                    input_fifo_path: None,
                    last_offset: 0,
                    relay_last_offset: None,
                }
            };
            let original = binding("original");
            let marker = session_temp_path(LOGICAL, "spawn_nonce");
            std::fs::write(&marker, herdr::EXECUTION).unwrap();
            dedupe::install_herdr_execution(LOGICAL, herdr::EXECUTION);
            if phase != "unproven" {
                dedupe::register_tmux_channel(LOGICAL, CHANNEL);
            }
            dedupe::register_tmux_runtime_binding(LOGICAL, original.clone());
            dedupe::register_tmux_channel(LOGICAL, CHANNEL);
            dedupe::admit_herdr_execution(LOGICAL, herdr::EXECUTION);
            assert_eq!(
                dedupe::owner_channel_for_tmux_session(LOGICAL),
                Some(CHANNEL)
            );
            assert_eq!(
                dedupe::runtime_binding_for_tmux_session(LOGICAL).as_ref(),
                Some(&original)
            );
            let events = binding_events::records_strict(CHANNEL).unwrap().unwrap();
            assert_eq!(events.is_empty(), phase == "unproven");
            assert_eq!(
                events
                    .last()
                    .and_then(|event| event.execution_nonce.as_deref()),
                (phase != "unproven").then_some(herdr::EXECUTION)
            );
            let expected = match phase.as_str() {
                "successor" => {
                    let next = binding("next");
                    let publish = next.clone();
                    probe_after_settlement(Box::new(move || {
                        Box::pin(async move {
                            dedupe::install_herdr_execution(LOGICAL, NEXT);
                            std::fs::write(marker, NEXT).unwrap();
                            dedupe::register_tmux_runtime_binding(LOGICAL, publish);
                            dedupe::admit_herdr_execution(LOGICAL, NEXT);
                        })
                    }));
                    Some(next)
                }
                "unproven" => Some(original),
                _ => None,
            };
            let app = herdr_terminate_test_app(None, Some(registry), Some(pool.clone()));
            let (status, reply) =
                post(&app, LOOPBACK, &[JSON], &body(&key, herdr::EXECUTION)).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{reply}");
            assert_eq!(reply["result"], "retired");
            assert_eq!(
                shared.tmux_watchers.owner_channel_for_tmux_session(LOGICAL),
                None
            );
            if expected.is_none() {
                let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
                    assert_eq!(poll_claude_owner_for_test(&shared, LOGICAL), None);
                });
                assert_eq!(logs.matches("dropping (drift alert)").count(), 0, "{logs}");
            }
            assert_eq!(
                dedupe::owner_channel_for_tmux_session(LOGICAL),
                expected.as_ref().map(|_| CHANNEL)
            );
            assert_eq!(dedupe::runtime_binding_for_tmux_session(LOGICAL), expected);
            drop(app);
            pool.close().await;
            db.drop().await;
        });
}
