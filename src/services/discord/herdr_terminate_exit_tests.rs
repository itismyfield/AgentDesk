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
    use crate::services::discord::tui_prompt_relay::poll_owner_for_test;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::session_temp_path;
    use crate::services::tmux_common::spawn_markers::stamp_spawn_markers;
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, HookBindingEnvelope, PreparedIncarnation,
    };
    use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding, binding_events};
    use binding_events::{BindingTarget, HookSignal};

    const NEXT: &str = "next-execution";
    if !herdr::is_child() {
        let path = concat!(
            module_path!(),
            "::terminate_dedupe_mirror_drops_only_the_proven_execution_pg"
        );
        let mut failures = Vec::new();
        for phase in [
            "retired",
            "successor",
            "unproven",
            "clear",
            "cold",
            "deleted",
            "replaced",
            "placeholder",
            "pending-placeholder",
            "channel",
            "foreign",
            "foreign-clear",
            "foreign-placeholder",
        ] {
            let home = tempfile::tempdir().unwrap();
            let output = herdr::child_command(path, CHANNEL, home.path())
                .env(PHASE, phase)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            if !output.status.success() || !stdout.contains("test result: ok. 1 passed;") {
                failures.push(format!(
                    "{phase}: {stdout}\n{}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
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
            let phase = phase.as_str();
            let codex = phase.ends_with("placeholder");
            let (provider, logical) = if codex {
                (ProviderKind::Codex, "AgentDesk-codex-retire-mirror")
            } else {
                (ProviderKind::Claude, "AgentDesk-claude-retire-mirror")
            };
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                pool.clone(),
            ));
            shared.settings.write().await.provider = provider.clone();
            let registry =
                std::sync::Arc::new(crate::services::discord::health::HealthRegistry::new());
            let name = provider.as_str();
            registry.register(name.to_owned(), shared.clone()).await;
            let key = format!("{name}/{}/{}:{logical}", shared.token_hash, herdr::NODE);
            let launch = PreparedIncarnation::create(BindingContext {
                schema: 1,
                provider: name.into(),
                created_at: chrono::Utc::now(),
                execution_nonce: herdr::EXECUTION.into(),
                tmux_session: logical.into(),
                channel_id: Some(CHANNEL),
                owner_runtime_root: crate::services::session_host::current_tmux_owner_marker(),
                host: None,
                expected_native_session_id: None,
                launch_mode: "fresh".into(),
                provider_root: codex.then(|| root.path().to_owned()),
                first_prompt_digest: None,
                source_policy: None,
                resume_start: None,
            })
            .unwrap();
            let _switches = rig
                .bind_as(
                    &pool,
                    (&shared.token_hash, &key),
                    herdr::HostedState::Bound,
                    name,
                    &launch.path,
                )
                .await;
            let binding = |session: &str| TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::ClaudeTui,
                output_path: root
                    .path()
                    .join(format!("{session}.jsonl"))
                    .display()
                    .to_string(),
                session_id: Some(session.into()),
                relay_output_path: None,
                input_fifo_path: None,
                last_offset: 0,
                relay_last_offset: None,
            };
            let id = uuid::Uuid::new_v4().to_string();
            let original = binding(&id);
            let transcript = &original.output_path;
            let row = format!("{}\n", serde_json::json!({"type":"mode","sessionId":id}));
            let foreign = phase.starts_with("foreign");
            let previous = foreign.then(|| {
                let mut context = launch.context.clone();
                context.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
                PreparedIncarnation::create(context).unwrap()
            });
            let initial = previous.as_ref().unwrap_or(&launch);
            let nonce = stamp_spawn_markers(logical, Some(initial)).unwrap();
            dedupe::install_herdr_execution(logical, &nonce);
            if codex {
                dedupe::register_codex_herdr_placeholder(logical, CHANNEL);
                if phase != "placeholder" {
                    let envelope = HookBindingEnvelope::capture_from_env(name, |key| {
                        (key == "AGENTDESK_BINDING_CONTEXT").then(|| initial.path.clone().into_os_string())
                    });
                    let hook = HookSignal::from_payload_for_test(
                        "session_start",
                        &serde_json::json!({
                            "source": "startup",
                            "transcript_path": root.path().join(format!("rollout-2026-12-12T10-00-00-{id}.jsonl"))
                        }),
                    );
                    dedupe::observe_codex_herdr_hook(&id, &hook, Some(&envelope)).unwrap();
                }
            } else if phase == "channel" {
                dedupe::register_tmux_channel(logical, CHANNEL);
            } else {
                if phase != "cold" {
                    std::fs::write(transcript, &row).unwrap();
                }
                if phase != "unproven" {
                    dedupe::register_tmux_channel(logical, CHANNEL);
                }
                dedupe::register_tmux_runtime_binding(logical, original.clone());
                dedupe::register_tmux_channel(logical, CHANNEL);
            }
            if foreign {
                stamp_spawn_markers(logical, Some(&launch)).unwrap();
                dedupe::install_herdr_execution(logical, herdr::EXECUTION);
                if codex {
                    dedupe::register_codex_herdr_placeholder(logical, CHANNEL);
                }
            }
            dedupe::admit_herdr_execution(logical, herdr::EXECUTION);
            match phase {
                "retired" | "clear" | "foreign-clear" => {
                    dedupe::register_provider_session(name, "launch", logical);
                    let payload = if phase.ends_with("clear") {
                        uuid::Uuid::new_v4().to_string()
                    } else {
                        id.clone()
                    };
                    let hook = HookSignal::from_payload_for_test(
                        "session_start",
                        &serde_json::json!({
                            "source": "clear", "transcript_path": binding(&payload).output_path,
                        }),
                    );
                    let (adopted, skip) =
                        dedupe::adopt_claude_continuation_explained("launch", &payload, &hook)
                            .unwrap();
                    assert_eq!(skip, None);
                    assert_eq!(adopted.is_some(), phase == "retired");
                }
                "deleted" => std::fs::remove_file(transcript).unwrap(),
                "replaced" => {
                    std::fs::rename(transcript, root.path().join("moved")).unwrap();
                    std::fs::write(transcript, &row).unwrap();
                }
                _ => {}
            }
            let current = dedupe::runtime_binding_for_tmux_session(logical);
            assert_eq!(
                dedupe::owner_channel_for_tmux_session(logical),
                Some(CHANNEL)
            );
            if codex {
                let placeholder = current.as_ref().unwrap();
                assert_eq!(placeholder.runtime_kind, RuntimeHandoffKind::CodexTui);
                assert!(placeholder.output_path.is_empty() && placeholder.session_id.is_none());
            } else {
                assert_eq!(current.as_ref(), (phase != "channel").then_some(&original));
            }
            let events = binding_events::records_strict(CHANNEL).unwrap().unwrap();
            match phase {
                "unproven" | "channel" | "placeholder" => assert!(events.is_empty()),
                _ => {
                    let last = events.last().unwrap();
                    assert_eq!(events[0].execution_nonce.as_deref(), Some(nonce.as_str()));
                    let latest = if phase.ends_with("clear") {
                        herdr::EXECUTION
                    } else {
                        nonce.as_str()
                    };
                    assert_eq!(last.execution_nonce.as_deref(), Some(latest));
                    assert_eq!(
                        matches!(last.new, BindingTarget::Pending { .. }),
                        phase.ends_with("clear") || phase == "cold" || codex
                    );
                }
            }
            assert_eq!(
                dedupe::hook_adopted_claude_session_id(logical).as_deref(),
                (phase == "retired").then_some(id.as_str())
            );
            let expected = match phase {
                "successor" => {
                    let next = binding("next");
                    std::fs::write(&next.output_path, b"").unwrap();
                    let publish = next.clone();
                    probe_after_settlement(Box::new(move || {
                        Box::pin(async move {
                            dedupe::install_herdr_execution(logical, NEXT);
                            std::fs::write(session_temp_path(logical, "spawn_nonce"), NEXT)
                                .unwrap();
                            dedupe::register_tmux_runtime_binding(logical, publish);
                            dedupe::admit_herdr_execution(logical, NEXT);
                        })
                    }));
                    Some(next)
                }
                _ if phase == "unproven" || foreign => current,
                _ => None,
            };
            let app = herdr_terminate_test_app(None, Some(registry), Some(pool.clone()));
            let (status, reply) =
                post(&app, LOOPBACK, &[JSON], &body(&key, herdr::EXECUTION)).await;
            assert_eq!(status, axum::http::StatusCode::OK, "{reply}");
            assert_eq!(reply["result"], "retired");
            assert_eq!(
                shared.tmux_watchers.owner_channel_for_tmux_session(logical),
                None
            );
            if expected.is_none() {
                let logs = crate::logging::tests::capture_logs_with_default_filter(|| {
                    assert_eq!(poll_owner_for_test(&shared, &provider, logical), None);
                });
                assert_eq!(logs.matches("dropping (drift alert)").count(), 0, "{logs}");
            }
            assert_eq!(
                dedupe::owner_channel_for_tmux_session(logical),
                expected.as_ref().map(|_| CHANNEL)
            );
            assert_eq!(dedupe::runtime_binding_for_tmux_session(logical), expected);
            assert_eq!(dedupe::hook_adopted_claude_session_id(logical), None);
            drop(app);
            pool.close().await;
            db.drop().await;
        });
}
