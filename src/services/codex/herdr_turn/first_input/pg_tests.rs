use super::claude_herdr_first_input::owned_launch;
use crate::db::dispatched_sessions::hosted_execution::{HostedExecution, HostedOwner, HostedState};
use crate::db::dispatched_sessions::hosted_execution::{HostedLocation, SourceRef};
use crate::services::claude::herdr_turn::not_held;
use crate::services::codex::herdr_turn::pending_lookup_probe;
use crate::services::codex::herdr_turn::{
    CodexHerdrTurn, logged_source_for_test as logged_source, submit_for_test as submit,
    submit_owned_for_test as submit_owned,
};
use crate::services::discord::queue_io::input_owner::cold::v2_cold_observed;
use crate::services::discord::queue_io::v2_cold_fixture_test_support::v2_cold_fixture;
use crate::services::herdr_launch::HerdrLaunchEndpoint;
use crate::services::session_host;
use crate::services::session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION};
use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
use serde_json::json;

#[path = "pg_tests/pending_lookup_tests.rs"]
mod pending_lookup;

#[test]
fn cold_codex_herdr_submit_keeps_hold_and_returns_before_session_start_pg() {
    run_case(Case::Submitted);
}

#[test]
fn cold_codex_herdr_payload_commit_refusal_preserves_raw_and_hold_with_zero_keys_pg() {
    run_case(Case::CommitRefused);
}

#[test]
fn cold_codex_herdr_pending_restore_refusal_proves_not_sent_before_payload_pg() {
    run_case(Case::RestoreRefused);
}

#[test]
fn codex_created_submit_worker_keeps_origin_clear_scope_pg() {
    run_case(Case::WorkerClear);
}

#[test]
fn clear_between_codex_submit_check_and_effect_sends_no_keys_pg() {
    run_case(Case::ClearChecked);
}

#[test]
fn cold_codex_herdr_submit_delivers_once_after_the_start_signal_pg() {
    run_case(Case::Starting);
}

#[test]
fn cold_codex_herdr_submit_delivers_original_once_after_provider_exit_pg() {
    run_case(Case::Exited);
}

#[test]
fn cold_codex_herdr_submit_sends_no_key_without_a_start_signal_pg() {
    run_case(Case::NeverReady);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Submitted,
    Starting,
    Exited,
    NeverReady,
    PendingLookup,
    CommitRefused,
    RestoreRefused,
    WorkerClear,
    ClearChecked,
}

fn run_case(case: Case) {
    let refuse_commit = case == Case::CommitRefused;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let rig = HerdrRig::start();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .on_thread_start(rig.thread_installer(NODE, KEY, SESSION))
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let _entered = rt.enter();
    let db = rt.block_on(crate::db::test_postgres_db::TestPostgresDb::create());
    let pool = rt.block_on(db.connect_and_migrate());
    let _registry = rig.registry_on_this_thread();
    let nonce = "11223344556677889900aabbccddeeff";
    let context = rig.context(nonce);
    let mut prepared: crate::services::tui_prompt_dedupe::binding_context::BindingContext =
        serde_json::from_slice(&std::fs::read(&context).unwrap()).unwrap();
    prepared.provider = "codex".into();
    let context = PreparedIncarnation::create(prepared.clone()).unwrap().path;

    let owner = HostedOwner {
        provider: "codex".into(),
        discord_token_hash: "cold-token".into(),
        channel_id: "7272392".into(),
        logical_key: "cold-codex-herdr-ticket".into(),
        owner_node: NODE.into(),
        runtime_root: "test".into(),
    };
    let mut expected = rig.expected(nonce);
    expected.binding_provider = "codex".into();
    let mut record = HostedExecution {
        ownership: Default::default(),
        schema: 1,
        state: HostedState::Pending,
        execution_nonce: nonce.into(),
        owner: owner.clone(),
        location: Some(HostedLocation {
            host: "herdr".into(),
            execution_node: NODE.into(),
            endpoint_config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            named_session: SESSION.into(),
            pane_id: PANE.into(),
        }),
        expected: Some(expected),
        source_ref: SourceRef {
            runtime_root: "test".into(),
            channel: "7272392".into(),
            provider: "codex".into(),
            logical_key: owner.logical_key.clone(),
            execution_nonce: nonce.into(),
            initial_source: None,
            baseline_event_seq: None,
        },
    };
    let mut initial = record.clone();
    if case == Case::Exited {
        let previous = "0123456789abcdef0123456789abcdef";
        initial.execution_nonce = previous.into();
        initial.source_ref.execution_nonce = previous.into();
        initial.expected.as_mut().unwrap().binding_nonce = previous.into();
        record.expected.as_mut().unwrap().provider_process.start = "darwin:1005.000000".into();
        prepared.execution_nonce = previous.into();
        rig.run_provider(&PreparedIncarnation::create(prepared).unwrap().path, false);
    } else {
        rig.run_provider(&context, false);
    }
    rt.block_on(sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, 'codex', 'idle', 'discord_channel', $2, $3, $4)")
        .bind(format!("codex/cold-token/{NODE}:{}", owner.logical_key)).bind("cold-token").bind("7272392").bind(serde_json::to_value(&initial).unwrap()).execute(&pool)).unwrap();
    if case == Case::Exited {
        recover_exited(
            &rt,
            &pool,
            &rig,
            &initial.execution_nonce,
            &record,
            &context,
        );
    }
    if matches!(case, Case::Starting | Case::Exited) {
        rig.show_titles(&[None, Some("work")]);
    }
    if case == Case::Starting {
        rig.answer(
            "pane.read",
            json!({"type":"pane_read","read":{"pane_id":PANE,"source":"recent_unwrapped",
                "text":"›\n\n  gpt 5.5 codex xhigh · Fast off · Context 100% left",
                "revision":1,"truncated":false}}),
        );
    }
    if case == Case::NeverReady {
        rig.show_titles(&[None]);
    }
    let turn = CodexHerdrTurn {
        pool: &pool,
        owner,
        channel_id: 7272392,
        endpoint: HerdrLaunchEndpoint {
            execution_node: NODE.into(),
            config_key: KEY.into(),
            socket_addr: rig.socket().display().to_string(),
            herdr_session: SESSION.into(),
        },
        row: None,
        prompt: "raw\nattachment + voice _ literal",
        working_dir: "/tmp",
        system_prompt: None,
        allowed_tools: &[],
        model: None,
        effort: None,
        fast_mode: None,
        compact_token_limit: None,
        cancel: None,
        bootstrap: false,
    };
    std::fs::write(
        session_host::session_temp_path(&turn.owner.logical_key, "host_kind"),
        "herdr",
    )
    .unwrap();
    std::fs::write(
        session_host::session_temp_path(&turn.owner.logical_key, "spawn_nonce"),
        if case == Case::RestoreRefused {
            "ffeeddccbbaa00998877665544332211"
        } else {
            nonce
        },
    )
    .unwrap();
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let mailbox = registry.handle(poise::serenity_prelude::ChannelId::new(727399));
    rt.block_on(v2_cold_fixture(&mailbox, root.path().join("herdr-owner.json"),json!({"nonce":"codex-herdr-scope","provider":"codex","target":{"host":"herdr","owner":turn.owner.logical_key,"root":"test","execution_nonce":nonce},"source":{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}),turn.prompt.into(),727399)).unwrap();
    let effect_pool = pool.clone();
    let effect_owner = turn.owner.clone();
    let effect_endpoint = turn.endpoint.clone();
    let effect_record = record.clone();
    let install_worker = rig.thread_installer(NODE, KEY, SESSION);
    let commit_path = crate::config::runtime_root()
        .unwrap()
        .join("runtime/discord_pending_queue/cold-matrix/727399-herdr-owner.json");
    let (attempt, outcome) = rt
        .block_on(v2_cold_observed(
            &mailbox,
            1,
            std::sync::Arc::new(|| 10000),
            move |frame| {
                assert!(
                    crate::services::tui_input::human_frame::history::v2::scoped_source().is_some(),
                    "actual Codex Herdr submit requires exact source scope"
                );
                assert!(
                    crate::services::claude_tui::owner_input::active(),
                    "actual Codex Herdr submit requires owner scope"
                );
                let turn = CodexHerdrTurn {
                    pool: &effect_pool,
                    owner: effect_owner,
                    channel_id: 7272392,
                    endpoint: effect_endpoint,
                    row: None,
                    prompt: &frame,
                    working_dir: "/tmp",
                    system_prompt: None,
                    allowed_tools: &[],
                    model: None,
                    effort: None,
                    fast_mode: None,
                    compact_token_limit: None,
                    cancel: None,
                    bootstrap: false,
                };
                owned_launch::with_attempt(
                    &turn.owner,
                    turn.channel_id,
                    case == Case::ClearChecked,
                    refuse_commit.then_some(commit_path.as_path()),
                    || {
                        if case == Case::WorkerClear {
                            let hook = owned_launch::worker(
                                turn.owner.clone(),
                                turn.channel_id,
                                frame.clone(),
                                install_worker,
                            );
                            submit_owned(
                                &turn,
                                hook,
                                crate::services::claude_tui::owner_input::Lineage::Created,
                                &effect_record,
                            )
                            .map(Some)
                        } else {
                            let submit =
                                || submit(&turn, &tokio::runtime::Handle::current(), nonce);
                            let result = if case == Case::PendingLookup {
                                pending_lookup_probe::check_unlocked(
                                    &turn.owner.logical_key,
                                    submit,
                                )
                            } else {
                                submit()
                            };
                            if case == Case::Submitted && result.is_ok() {
                                let clear = crate::services::herdr_launch::clear_epoch::begin_clear(
                                    &turn.owner.provider,
                                    &turn.owner.discord_token_hash,
                                    turn.channel_id,
                                );
                                assert!(
                                    !clear.overlapped_startup(),
                                    "physical submit ends startup before Source observation"
                                );
                            }
                            result
                        }
                    },
                )
            },
        ))
        .unwrap();
    let owner_snapshot = rt
        .block_on(mailbox.v2_request(|s| s.as_ref().unwrap().json()))
        .unwrap();
    let result = outcome.result;
    if case == Case::WorkerClear {
        assert!(
            rig.sends().is_empty(),
            "worker must retain the origin epoch scope"
        );
        let error = result.err().expect("worker must reject the origin epoch");
        assert!(error.contains("clear_epoch_changed"), "{error}");
        return;
    }
    if case == Case::ClearChecked {
        assert!(
            rig.sends().is_empty(),
            "clear precedes actual Codex paste/Enter"
        );
        assert!(result.is_err());
        assert_eq!(
            owner_snapshot["head_injection"]["payload_window"]["kind"],
            "bootstrap"
        );
        assert!(
            outcome.not_sent.is_some(),
            "actual owner observes the epoch veto"
        );
        return;
    }
    if case == Case::RestoreRefused {
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.contains("Pending execution changed"))
        );
        assert!(
            rig.sends().is_empty(),
            "restore refusal sends no content or Enter"
        );
        assert!(
            not_held(nonce).is_ok(),
            "restore refusal creates no input hold"
        );
        assert_eq!(
            owner_snapshot["head_injection"]["payload_window"]["kind"],
            "bootstrap"
        );
        assert_eq!(
            owner_snapshot["head_injection"]["original"]["text"],
            turn.prompt
        );
        let proof = outcome
            .not_sent
            .expect("restore refusal proves not-sent in the actual owner scope");
        assert_eq!(
            proof.into_reason(&attempt).unwrap(),
            "vetoed: pending_restore_refused"
        );
        return;
    }
    if case == Case::NeverReady {
        assert!(rig.sends().is_empty(), "{:?}", rig.sends());
        assert!(result.is_err());
        assert!(not_held(nonce).is_ok(), "the next input may start");
        assert_eq!(
            owner_snapshot["head_injection"]["original"]["text"],
            turn.prompt
        );
        let mut proof = outcome.not_sent.expect("no key reached the pane");
        assert!(
            proof.take_preparation_watch().is_none(),
            "the owner, not the screen, decides when the input resumes"
        );
        return;
    }
    if refuse_commit {
        owned_launch::refused(
            &owner_snapshot,
            nonce,
            turn.prompt,
            rig.sends().len(),
            result.is_err(),
        );
        return;
    }
    assert_eq!(
        owner_snapshot["head_injection"]["payload_window"]["kind"], "started",
        "actual submit must commit payload in owner scope"
    );
    let submitted = result
        .unwrap()
        .expect("Codex physical submit returns its observer");
    assert!(
        logged_source(&turn, nonce).is_none(),
        "cold Codex submit must not await its own Source"
    );
    assert!(
        not_held(nonce).is_err(),
        "Codex hold stays until observer binds its Source"
    );
    let sends = rig.sends();
    assert_eq!(
        sends.len(),
        2,
        "Codex Herdr sends one paste and Enter: {sends:?}"
    );
    if case == Case::Exited {
        assert_eq!(sends[0]["pane_id"], PANE);
        assert_eq!(
            sends[0]["text"],
            format!("\x1b[200~{}\x1b[201~", turn.prompt)
        );
    }
    assert_eq!(sends[1], json!({"pane_id": PANE, "keys": ["enter"]}));
    assert!(
        !matches!(submitted.logged_for_test().has_changed(), Ok(true)),
        "no invented SessionStart wakes the observer"
    );
    assert!(
        serde_json::to_string(&sends)
            .unwrap()
            .contains("attachment + voice"),
        "Codex Herdr preserves prepared bytes"
    );
}

fn recover_exited(
    rt: &tokio::runtime::Runtime,
    pool: &sqlx::PgPool,
    rig: &HerdrRig,
    previous: &str,
    next: &HostedExecution,
    context: &std::path::Path,
) {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookup, bind_pg, install_pending_pg, record_launch_evidence_pg,
    };
    use crate::services::herdr_launch::retire;
    use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};

    let read = || {
        let HostedLookup::Found(row) =
            rt.block_on(crate::services::claude::herdr_turn::load(pool, &next.owner))
        else {
            panic!("hosted execution missing")
        };
        row
    };
    rig.show_panes(&[PANE]);
    rig.foreground(&[PROVIDER]);
    assert_eq!(
        rt.block_on(bind_pg(pool, &read(), &next.owner, previous))
            .unwrap(),
        HostedCasOutcome::Written
    );
    let bound = read();
    assert!(!rt.block_on(retire::prove(&bound)).unwrap().ended);
    rig.foreground(&[SHELL]);
    rig.exists(PROVIDER, false);
    rt.block_on(retire::observed(pool, &bound, retire::Scope::Ended))
        .unwrap();
    let mut pending = next.clone();
    let location = pending.location.take().unwrap();
    let expected = pending.expected.take().unwrap();
    assert_eq!(
        rt.block_on(install_pending_pg(pool, &read(), pending))
            .unwrap(),
        HostedCasOutcome::Written
    );
    rig.run_provider(context, true);
    rig.exists(PROVIDER, true);
    rig.foreground(&[PROVIDER]);
    assert_eq!(
        rt.block_on(record_launch_evidence_pg(
            pool,
            &read(),
            &next.owner,
            &next.execution_nonce,
            location,
            expected,
        ))
        .unwrap(),
        HostedCasOutcome::Written
    );
}

#[test]
fn test_instance_codex_herdr_exec_preserves_declared_environment() {
    use crate::config::TestEnvVarGuard as Guard;
    use crate::services::codex::{
        CodexHerdrLaunchable, CodexLaunchOptions, prepare_codex_herdr_launch_for_test,
        resolve_codex_binary_for_test,
    };
    use crate::services::process::shell_escape;
    use crate::services::provider::ProviderKind;
    use crate::services::provider_auth_profile::{self as profiles, instance_env_tests as scope};
    use crate::services::tui_prompt_dedupe as dedupe;

    scope::with_instance(
        concat!(
            module_path!(),
            "::test_instance_codex_herdr_exec_preserves_declared_environment"
        ),
        || {
            let _state = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let instance = crate::config::test_instance::current().unwrap().unwrap();
            let binary = scope::fake_provider(&instance.root, "codex");
            let env_capture = instance.root.join("codex.env");
            let script = std::fs::read_to_string(&binary).unwrap();
            std::fs::write(
                &binary,
                format!(
                    "{script}env > {}\n",
                    shell_escape(env_capture.to_str().unwrap())
                ),
            )
            .unwrap();
            let _binary =
                Guard::set_path_after_shared_test_env_lock("AGENTDESK_CODEX_PATH", &binary);
            let _hooks = Guard::set_value_after_shared_test_env_lock(
                "AGENTDESK_CODEX_DIRECT_TUI_HOOKS",
                "1".as_ref(),
            );
            let _endpoint = crate::services::claude_tui::hook_server::publish_hook_endpoint(
                "http://127.0.0.1:9".into(),
            );
            let overlay = profiles::resolve(
                ProviderKind::Codex,
                Some("test-codex"),
                None,
                &profiles::queries::provider_auth_catalog(),
            )
            .unwrap();
            let home = overlay.home.as_deref().unwrap();
            let name = format!("{}-codex-herdr-env", instance.tmux.prefix);
            let prepared = PreparedIncarnation::prepare_at(
                "codex",
                &name,
                None,
                None,
                false,
                Some(home.join("sessions")),
            )
            .unwrap();
            let prompt = "isolated Herdr input 한글";
            let options = CodexLaunchOptions::new(prompt).with_cwd(instance.root.to_str());
            let launchable = CodexHerdrLaunchable::from_parts_for_test(
                binary.display().to_string(),
                resolve_codex_binary_for_test(),
                "legacy",
            );
            let herdr = prepare_codex_herdr_launch_for_test(
                &prepared,
                &launchable,
                &options,
                &overlay,
                home,
            )
            .unwrap();
            let mut output = std::process::Command::new("/bin/bash")
                .args(["-c", &herdr.command])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("MEMENTO_ACCESS_KEY", "synthetic-parent")
                .envs([
                    ("HERDR_ENV", "1"),
                    ("HERDR_PANE_ID", "w1:p1"),
                    ("HERDR_SOCKET_PATH", "/pane/herdr.sock"),
                    ("HERDR_SESSION", "pane-session"),
                    ("HERDR_BIN_PATH", "/pane/herdr"),
                    ("HERDR_CONFIG_PATH", "/pane/config"),
                    ("HERDR_TAB_ID", "t1"),
                    ("HERDR_WORKSPACE_ID", "w1"),
                ])
                .output()
                .unwrap();
            let untitled = output.stdout.strip_prefix(b"\x1b]0;\x07");
            output.stdout = untitled.expect("the pane drops its old title").to_vec();
            scope::assert_child_environment(output, &instance.root, "native-capture");
            let env = std::fs::read_to_string(env_capture).unwrap();
            let mut herdr_env = env
                .lines()
                .filter(|line| line.starts_with("HERDR_"))
                .collect::<Vec<_>>();
            herdr_env.sort_unstable();
            assert_eq!(herdr_env, ["HERDR_ENV=1", "HERDR_PANE_ID=w1:p1"]);
            let args = std::fs::read_to_string(instance.root.join("codex.argv")).unwrap();
            assert!(args.lines().any(|arg| arg == "--no-daemon"));
            assert!(args.contains(r#"tui.terminal_title=["activity","project-name"]"#));
            assert!(!args.lines().any(|arg| arg == prompt));
        },
    );
}
