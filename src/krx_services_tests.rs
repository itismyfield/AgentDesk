//! KRX services tests that call root-crate items, declared here so they leave the KRX crate.
//! Each file stays in place; every `mod` keeps the `cfg(test)` chain of its original declaration.

#[path = "services/cluster/intake_router_hook/o_input/fallback_route_tests.rs"]
mod cluster_fallback_route;
#[path = "services/cluster/intake_worker/first_poll_readiness_tests.rs"]
mod cluster_intake_worker_first_poll_readiness;
#[path = "services/cluster/intake_worker/o_route_tests.rs"]
mod cluster_intake_worker_o_route;
#[path = "services/cluster/intake_worker/owner_fence_pg_tests.rs"]
mod cluster_intake_worker_owner_fence_pg;
#[path = "services/cluster/intake_worker/replay_hold_tests.rs"]
mod cluster_intake_worker_replay_hold;
#[path = "services/cluster/intake_router_hook/owner_record/event_tests.rs"]
mod cluster_owner_record_event;
#[path = "services/discord/session_canonical_identity/krx_services_dl_tests/intake_worker_executor_tests.rs"]
pub(crate) mod intake_worker_executor_tests;
#[path = "services/session_forwarding/probe/tests.rs"]
mod session_forwarding_probe;

/// A hook relay worker handoff is served before argument parsing with the codex absence reader
/// already installed: each worker's own error returns.
/// Each handoff runs in a child of this test, so the env change never reaches the test process.
#[test]
fn run_from_args_serves_a_hook_relay_worker_handoff_before_parsing_arguments() {
    use crate::services::claude_tui::hook_relay::{
        failure_marker_worker_env_for_test, non_wait_relay_worker_env_for_test,
    };
    const CELL: &str = "ADK_KRX_WORKER_HANDOFF_PROBE";
    const TEST: &str = "krx_services_tests::run_from_args_serves_a_hook_relay_worker_handoff_before_parsing_arguments";
    const WORKERS: [(&str, &str); 2] = [
        (
            failure_marker_worker_env_for_test(),
            "parse hook relay failure marker handoff",
        ),
        (
            non_wait_relay_worker_env_for_test(),
            "parse non-wait hook relay handoff",
        ),
    ];
    if let Some(cell) = std::env::var_os(CELL) {
        let (worker, parse_error) = WORKERS
            .iter()
            .find(|(worker, _)| cell == *worker)
            .expect("the cell names a worker env");
        let error = crate::run_from_args().expect_err("an unreadable handoff fails in the worker");
        let error = error.to_string();
        assert!(error.starts_with(parse_error), "{worker}: {error}");
        assert!(
            crate::services::discord::codex_absence::row::installed_for_test(),
            "{worker}: the codex absence reader is installed before the earliest entry branch"
        );
        return;
    }
    // A regression that reaches the server path must not find the real runtime root or config.
    let root = tempfile::tempdir().unwrap();
    for (worker, _) in WORKERS {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", TEST, "--nocapture"])
            .env(CELL, worker)
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("AGENTDESK_CONFIG", root.path().join("agentdesk.yaml"));
        // Only this worker's env is set, so the error names the branch `run_from_args` took.
        for (other, _) in WORKERS {
            child.env_remove(other);
        }
        let output = child.env(worker, "not a handoff").output().unwrap();
        assert!(output.status.success(), "{worker}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
            "{worker}: {output:?}"
        );
    }
}

/// The relay pane command starts the relay through this binary's entry; a dropped client leaves
/// the relay and agy running. This test's child process is the pane.
#[cfg(unix)]
#[test]
fn a_relay_pane_command_starts_the_relay_through_run_from_args() {
    use crate::services::agy_acp::lifecycle_tests::{alive, fake_launch, pid_file};
    use crate::services::agy_acp::plan::RecordedStdio;
    use crate::services::agy_acp::relay::Controller;
    use crate::services::agy_acp::relay::launch::RelayLaunch;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    const TEST: &str =
        "krx_services_tests::a_relay_pane_command_starts_the_relay_through_run_from_args";
    const PANE: &str = "ADK_KRX_RELAY_PANE_PROBE";
    if std::env::var_os(PANE).is_some() {
        crate::run_from_args().expect("the relay serves until agy exits");
        return;
    }
    let (tmp, root) = (
        tempfile::tempdir_in("/tmp").unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let owner = crate::db::dispatched_sessions::hosted_execution::HostedOwner {
        provider: "antigravity".into(),
        discord_token_hash: "discord_0123456789abcdef".into(),
        channel_id: "1479671301387059406".into(),
        logical_key: "AgentDesk-antigravity-relay".into(),
        owner_node: "test-node".into(),
        runtime_root: root.path().display().to_string(),
    };
    let plan = RecordedStdio {
        logical_channel: 1_479_671_301_387_059_406,
        endpoint: crate::services::herdr_launch::HerdrLaunchEndpoint {
            execution_node: "test-node".into(),
            config_key: "herdr.default".into(),
            socket_addr: "/adk/herdr.sock".into(),
            herdr_session: "agentdesk".into(),
        },
        owner,
        identity:
            crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: crate::services::session_host::ServerWitness::for_test(1),
    };
    let provider = fake_launch(tmp.path(), "pane");
    let entry = std::env::current_exe().unwrap();
    let relays = tmp.path().join("relays");
    let relay = RelayLaunch::prepare(&relays, plan, &provider, "cfg".into(), &entry).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        // The pane types the command; libtest's arguments select the child's entry branch.
        let pane = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("{} --exact {TEST} --nocapture", relay.command()))
            .env(PANE, "1")
            .env("AGENTDESK_ROOT_DIR", root.path())
            .env("AGENTDESK_CONFIG", root.path().join("agentdesk.yaml"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let first = await_within(relay.attach(WAIT_CAP), WAIT_CAP)
            .await
            .unwrap();
        let pid = pid_file(tmp.path(), "pane.log.pid");
        drop(first);
        let again = await_within(relay.attach(WAIT_CAP), WAIT_CAP)
            .await
            .unwrap();
        assert!(again.barrier().start > 0);
        let mut foreign = relay.header().clone();
        foreign.execution_nonce = uuid::Uuid::new_v4();
        let foreign = await_within(Controller::attach(relay.dir(), &foreign), WAIT_CAP).await;
        assert!(foreign.is_err());
        assert!(alive(pid), "agy outlives the dropped clients");
        assert_eq!(unsafe { libc::kill(-(pid as i32), libc::SIGKILL) }, 0);
        let output = await_within(pane.wait_with_output(), WAIT_CAP)
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    });
}

#[cfg(unix)]
#[test]
fn recorded_relay_enters_from_test_instance_herdr_home() {
    use crate::config::test_instance::{self, test_support};
    use crate::services::agy_acp::{Launch, plan::RecordedStdio, relay::launch::RelayLaunch};
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::session_host::ServerWitness;
    const TEST: &str = "krx_services_tests::recorded_relay_enters_from_test_instance_herdr_home";
    const ROLE: &str = "ADK_RELAY_ENTRY_TEST";
    match std::env::var(ROLE).as_deref() {
        Ok("cli") => {
            assert!(
                crate::run_from_args()
                    .unwrap_err()
                    .to_string()
                    .contains("test instance host declaration rejected")
            );
            return;
        }
        Ok("relay") => return crate::run_from_args().unwrap(),
        Ok("prepare") => test_instance::initialize().unwrap(),
        _ => {
            let (_temp, root) = test_support::fixture();
            for role in ["cli", "prepare"] {
                let mut child = test_support::command(&root);
                if role == "cli" {
                    child.env("HOME", root.join("herdr-home"));
                }
                let result = child
                    .args(["--exact", TEST])
                    .env(ROLE, role)
                    .current_dir(&root)
                    .output()
                    .unwrap();
                test_support::assert_single_test_passed(&result, TEST);
            }
            return;
        }
    }
    let root = &test_instance::current().unwrap().unwrap().root;
    let mut owner = crate::db::dispatched_sessions::hosted_execution::test_support::owner("7");
    owner.provider = "antigravity".into();
    owner.runtime_root = root.display().to_string();
    let plan = RecordedStdio {
        logical_channel: 7,
        endpoint: HerdrLaunchEndpoint {
            execution_node: owner.owner_node.clone(),
            config_key: "test".into(),
            socket_addr: root.join("runtime/herdr/socket").display().to_string(),
            herdr_session: "test".into(),
        },
        owner,
        identity:
            crate::db::dispatched_session_canonical_identity::SessionIdentityKind::DiscordChannel,
        execution_nonce: uuid::Uuid::new_v4(),
        witness: ServerWitness::for_test(1),
    };
    let provider = Launch {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), r#"printf %s "$RELAY_PROOF" > proof"#.into()],
        cwd: root.clone(),
        env: vec![("RELAY_PROOF".into(), "served".into())],
        resolution: None,
        unset_env: vec![],
    };
    let relay = RelayLaunch::prepare(
        &root.join("ar"),
        plan,
        &provider,
        "test".into(),
        &std::env::current_exe().unwrap(),
    )
    .unwrap();
    let result = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{} --exact {TEST}", relay.command()))
        .env(ROLE, "relay")
        .env("HOME", root.join("herdr-home"))
        .env("XDG_CONFIG_HOME", root.join("herdr-home/.config"))
        .env("XDG_STATE_HOME", root.join("herdr-home/state"))
        .env("XDG_DATA_HOME", root.join("herdr-home/data"))
        .env("XDG_CACHE_HOME", root.join("herdr-home/cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime/herdr"))
        .output()
        .unwrap();
    test_support::assert_single_test_passed(&result, TEST);
    assert!(relay.dir().is_dir());
    assert_eq!(std::fs::read(root.join("proof")).unwrap(), b"served");
}
