use super::*;
use crate::domain::lifecycle::InflightRestartMode;

#[cfg(unix)]
#[test]
fn b2b_real_sigterm_provider_persists_then_exits_its_original_process() {
    const MARKER: &str = "I3A_B2B_REAL_PROVIDER_SIGTERM";
    const CHANNEL: u64 = 6_325_811;
    if std::env::var_os(MARKER).is_some() {
        let _environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let mut original: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut original) },
            0
        );
        assert_eq!(original.sa_sigaction, libc::SIG_DFL);
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let shared = crate::services::discord::make_shared_data_for_tests();
                shared
                    .restart
                    .shutdown_remaining
                    .store(1, std::sync::atomic::Ordering::SeqCst);
                shared
                    .last_message_ids
                    .insert(ChannelId::new(CHANNEL), CHANNEL + 1);
                let checkpoint = runtime_store::last_message_root()
                    .unwrap()
                    .join("claude")
                    .join(format!("{CHANNEL}.txt"));
                std::fs::write(
                    std::env::var_os("I3A_B2B_CHECKPOINT_PATH").unwrap(),
                    checkpoint.to_string_lossy().as_bytes(),
                )
                .unwrap();
                let _handler = run_bot_spawn_sigterm_handler(&shared, ProviderKind::Claude);
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                loop {
                    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
                    assert_eq!(
                        unsafe { libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut current) },
                        0
                    );
                    if current.sa_sigaction != libc::SIG_DFL {
                        break;
                    }
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "production SIGTERM listener was never installed"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
                eprintln!("B2B_REAL_PROVIDER_SIGTERM {MARKER}");
                assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
                std::future::pending::<()>().await;
            });
        unreachable!();
    }
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("home")).unwrap();
    let path = root.join("checkpoint-path");
    let selector = concat!(
        module_path!(),
        "::b2b_real_sigterm_provider_persists_then_exits_its_original_process"
    );
    let selector = selector
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(selector);
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("TMPDIR", &root)
        .env("AGENTDESK_ROOT_DIR", &root)
        .env(MARKER, "1")
        .env("I3A_B2B_CHECKPOINT_PATH", &path)
        .args(["--exact", selector, "--nocapture", "--test-threads=1"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let output = crate::services::process::wait_with_output_timeout(
        child,
        std::time::Duration::from_secs(15),
        "real provider SIGTERM child",
    )
    .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("B2B_REAL_PROVIDER_SIGTERM"));
    let checkpoint = std::path::PathBuf::from(std::fs::read_to_string(path).unwrap());
    assert!(checkpoint.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(checkpoint).unwrap().trim(),
        (CHANNEL + 1).to_string()
    );
}
use crate::services::turn_orchestrator::{Intervention, InterventionMode, QueuePersistenceContext};

/// The actual handler marks every row it can from async code (an open row included),
/// still runs the final save after a row fails, and consumes its slot only after both saves.
#[cfg(unix)]
#[tokio::test]
async fn c2_sigterm_handler_dispatch_persists_and_consumes_shutdown_slot() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let channel = ChannelId::new(6_325_607);
    let (open, failed) = (6_325_946, 6_325_947);
    let root = inflight::inflight_runtime_root().unwrap();
    for row_channel in [channel.get(), open, failed] {
        let row = InflightTurnState::new(
            provider.clone(),
            row_channel,
            Some("shutdown-test".into()),
            7,
            row_channel + 10,
            row_channel + 20,
            "input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        inflight::save_inflight_state_create_new(&row).unwrap();
    }
    let row_path = |row_channel| inflight::inflight_state_path(&root, &provider, row_channel);
    let mut old: serde_json::Value =
        serde_json::from_slice(&std::fs::read(row_path(open)).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("finalizer_turn_id");
    std::fs::write(row_path(open), serde_json::to_vec_pretty(&old).unwrap()).unwrap();
    // A directory where the row lock file belongs makes this row's marker write fail.
    let lock = row_path(failed).with_extension("json.lock");
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    shared.last_message_ids.insert(channel, 99);
    // One remaining slot keeps this real handler path away from process::exit.
    shared
        .restart
        .shutdown_remaining
        .store(2, std::sync::atomic::Ordering::SeqCst);
    let (send, receive) = tokio::sync::oneshot::channel();
    let shared_at_final = shared.clone();
    SIGTERM_FOR_TEST.with(|slot| {
        *slot.borrow_mut() = Some(SigtermForTest {
            signal: receive,
            after_initial: Box::new(|| {}),
            before_final: Box::new(move || {
                let restart = &shared_at_final.restart;
                assert!(
                    !restart
                        .shutdown_counted
                        .load(std::sync::atomic::Ordering::SeqCst)
                );
                assert_eq!(
                    restart
                        .shutdown_remaining
                        .load(std::sync::atomic::Ordering::SeqCst),
                    2,
                    "slot consumed before the final save"
                );
                shared_at_final.last_message_ids.insert(channel, 100);
            }),
        })
    });
    let handler = run_bot_spawn_sigterm_handler(&shared, provider.clone());
    send.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), handler)
        .await
        .expect("handler completes")
        .expect("handler join");
    let checkpoint = runtime_store::last_message_root()
        .unwrap()
        .join("codex")
        .join(format!("{}.txt", channel.get()));
    assert_eq!(
        std::fs::read_to_string(&checkpoint)
            .ok()
            .map(|value| value.trim().to_owned()),
        Some("100".into()),
        "the final save did not run after the marking pass"
    );
    let event = inflight::short_pass_event_for_test().expect("the failed row is an error event");
    assert_eq!(event["failed"], serde_json::json!([failed]));
    assert_eq!(event["incomplete"], false);
    for row_channel in [channel.get(), open] {
        let row: InflightTurnState =
            serde_json::from_slice(&std::fs::read(row_path(row_channel)).unwrap()).unwrap();
        assert_eq!(
            row.restart_mode,
            Some(InflightRestartMode::DrainRestart),
            "channel {row_channel} left unmarked"
        );
    }
    assert!(
        shared
            .restart
            .shutdown_counted
            .load(std::sync::atomic::Ordering::SeqCst)
    );
    assert_eq!(
        shared
            .restart
            .shutdown_remaining
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

const SIGTERM_ISOLATION_CHILD_ENV: &str = "AGENTDESK_TEST_SIGTERM_ISOLATION_CHILD";
const SIGTERM_ISOLATION_PROOF: &str = "c2b-sigterm-isolation.proof";

/// An injected signal never installs the process-wide SIGTERM handler, and only a delivered one
/// persists and takes its slot; runs in a child process because the disposition is global.
#[cfg(unix)]
#[test]
fn c2b_injected_sigterm_never_installs_the_os_handler() {
    let test_name = concat!(
        "services::discord::runtime_bootstrap::shutdown::sigterm_tests::",
        "c2b_sigterm_isolation_child"
    );
    let temp = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(SIGTERM_ISOLATION_CHILD_ENV, "1")
        .env("AGENTDESK_ROOT_DIR", temp.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("spawn isolated sigterm child");
    assert!(status.success(), "isolated sigterm child failed");
    assert_eq!(
        std::fs::read_to_string(temp.path().join(SIGTERM_ISOLATION_PROOF))
            .ok()
            .as_deref(),
        Some("cancelled\ndelivered\n"),
        "the isolated child did not finish both cases"
    );
}

#[cfg(unix)]
#[test]
fn c2b_sigterm_isolation_child() {
    if std::env::var(SIGTERM_ISOLATION_CHILD_ENV).is_err() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let disposition = || unsafe {
        let mut current: libc::sigaction = std::mem::zeroed();
        assert_eq!(
            libc::sigaction(libc::SIGTERM, std::ptr::null(), &mut current),
            0
        );
        current.sa_sigaction
    };
    let checkpoint = |channel: ChannelId| {
        runtime_store::last_message_root()
            .unwrap()
            .join("codex")
            .join(format!("{}.txt", channel.get()))
    };
    // A cancelled source and a delivered one, in that order, through the actual handler.
    for delivered in [false, true] {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let channel = ChannelId::new(6_325_948 + u64::from(delivered));
        shared.last_message_ids.insert(channel, 99);
        shared
            .restart
            .shutdown_remaining
            .store(2, std::sync::atomic::Ordering::SeqCst);
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        SIGTERM_FOR_TEST.with(|slot| {
            *slot.borrow_mut() = Some(SigtermForTest {
                signal: receive,
                after_initial: Box::new(|| {}),
                before_final: Box::new(|| {}),
            })
        });
        runtime.block_on(async {
            let handler = run_bot_spawn_sigterm_handler(&shared, ProviderKind::Codex);
            if delivered {
                send.send(()).unwrap();
            } else {
                drop(send);
            }
            handler.await.expect("handler join");
        });
        assert_eq!(
            disposition(),
            libc::SIG_DFL,
            "delivered={delivered}: the OS handler was installed"
        );
        assert_eq!(
            shared
                .restart
                .shutdown_counted
                .load(std::sync::atomic::Ordering::SeqCst),
            delivered
        );
        assert_eq!(
            shared
                .restart
                .shutdown_remaining
                .load(std::sync::atomic::Ordering::SeqCst),
            if delivered { 1 } else { 2 }
        );
        assert_eq!(
            checkpoint(channel).exists(),
            delivered,
            "delivered={delivered}: persisted state mismatch"
        );
        // A case is recorded for the parent only once all of its assertions held.
        let root = std::path::PathBuf::from(std::env::var_os("AGENTDESK_ROOT_DIR").unwrap());
        let mut proof = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join(SIGTERM_ISOLATION_PROOF))
            .unwrap();
        let case = if delivered { "delivered" } else { "cancelled" };
        std::io::Write::write_all(&mut proof, format!("{case}\n").as_bytes()).unwrap();
    }
}

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "shutdown input".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test]
async fn c2_sigterm_initial_and_final_snapshots_bracket_the_marking_pass() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let legacy = ChannelId::new(6_325_591);
    let root = inflight::inflight_runtime_root().unwrap();
    shared
        .mailboxes
        .handle(legacy)
        .replace_queue(
            vec![item(legacy.get() + 10)],
            QueuePersistenceContext::new(&provider, &shared.token_hash, None),
        )
        .await;
    let row = InflightTurnState::new(
        provider.clone(),
        legacy.get(),
        Some("shutdown-test".into()),
        7,
        legacy.get() + 10,
        legacy.get() + 20,
        "input".into(),
        None,
        None,
        None,
        None,
        0,
    );
    inflight::save_inflight_state_create_new(&row).unwrap();
    shared.last_message_ids.insert(legacy, legacy.get() + 30);
    let queue_path = |channel: ChannelId| {
        runtime_store::runtime_root().unwrap().join(format!(
            "discord_pending_queue/codex/{}/{}.json",
            shared.token_hash,
            channel.get()
        ))
    };
    let legacy_row_path = inflight::inflight_state_path(&root, &provider, legacy.get());
    let checkpoint = runtime_store::last_message_root()
        .unwrap()
        .join("codex")
        .join(format!("{}.txt", legacy.get()));
    std::fs::remove_file(queue_path(legacy)).unwrap();

    let drains = persist_sigterm_state_with_boundaries(
        &shared,
        &provider,
        || {
            assert!(
                queue_path(legacy).exists(),
                "initial queue snapshot missing"
            );
            assert_eq!(
                std::fs::read_to_string(&checkpoint).unwrap().trim(),
                (legacy.get() + 30).to_string()
            );
            let row: InflightTurnState =
                serde_json::from_slice(&std::fs::read(&legacy_row_path).unwrap()).unwrap();
            assert_eq!(
                row.restart_mode, None,
                "marking ran before initial snapshot"
            );
            std::fs::remove_file(queue_path(legacy)).unwrap();
            shared.last_message_ids.insert(legacy, legacy.get() + 31);
        },
        || {
            let row: InflightTurnState =
                serde_json::from_slice(&std::fs::read(&legacy_row_path).unwrap()).unwrap();
            assert_eq!(row.restart_mode, Some(InflightRestartMode::DrainRestart));
            assert!(
                !queue_path(legacy).exists(),
                "final snapshot ran before marking"
            );
        },
    )
    .await;

    for drain in drains {
        assert!(
            drain.persistence_errors.is_empty(),
            "{:?}",
            drain.persistence_errors
        );
        assert_eq!(drain.queued_count, 1);
    }
    assert!(queue_path(legacy).exists(), "final queue snapshot missing");
    assert_eq!(
        std::fs::read_to_string(checkpoint).unwrap().trim(),
        (legacy.get() + 31).to_string()
    );
}

#[cfg(unix)]
#[test]
fn agy_print_restart_reaps_only_the_previous_local_generation() {
    use std::fs;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    use crate::services::agent_protocol::StreamMessage;
    use crate::services::platform::BinaryResolution;
    use crate::services::provider::CancelToken;
    use crate::services::stream_json_cli::{
        child_ownership,
        codec::AgyCodec,
        runner::{PreparedCommand, run_prepared},
    };

    const CASE: &str = "I8621_SUBPROCESS";
    const FIXTURE: &str = r#"#!/bin/sh
sleep 180 &
printf '%s %s\n' "$$" "$!" > "$AGY_FIXTURE.tmp"
mv "$AGY_FIXTURE.tmp" "$AGY_FIXTURE"
printf '%s\n' '{"event":"result","status":"SUCCESS","response":"partial agy response"}'
wait
"#;

    fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(Instant::now() < deadline, "fixture deadline expired");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn pids(root: &Path, name: &str) -> [u32; 2] {
        let text = until(|| fs::read_to_string(root.join(name)).ok());
        let mut fields = text.split_whitespace().map(|field| field.parse().unwrap());
        [fields.next().unwrap(), fields.next().unwrap()]
    }

    fn alive(pid: u32) -> bool {
        let status = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .unwrap();
        status.status.success()
            && !String::from_utf8_lossy(&status.stdout)
                .trim_start()
                .starts_with('Z')
    }

    fn launch(
        root: &Path,
        name: &str,
        token: Arc<CancelToken>,
    ) -> std::sync::mpsc::Receiver<StreamMessage> {
        let (tx, rx) = std::sync::mpsc::channel();
        let executable = root.join("agy");
        let command = PreparedCommand {
            executable: executable.clone(),
            resolution: BinaryResolution {
                requested_binary: "agy".into(),
                resolved_path: Some(executable.to_string_lossy().into_owned()),
                canonical_path: None,
                attempts: vec![],
                source: None,
                failure_kind: None,
                exec_path: None,
            },
            args: vec!["--print".into(), "test".into()],
            redacted_args: vec!["--print".into()],
            current_dir: root.to_path_buf(),
            env: vec![(
                "AGY_FIXTURE".into(),
                root.join(name).to_string_lossy().into_owned(),
            )],
            unset_env: vec![],
            codec: Box::new(AgyCodec::new()),
        };
        std::thread::spawn(move || {
            child_ownership::with_discord_turn(|| {
                run_prepared(command, tx, Duration::from_secs(30), Some(token))
            })
            .unwrap();
        });
        rx
    }

    if let Ok(case) = std::env::var(CASE) {
        let root = crate::config::runtime_root().unwrap();
        let singleton = crate::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        child_ownership::initialize(Some(&root), Some(&singleton));
        if case == "crash" {
            let _old = launch(&root, "old", Arc::new(CancelToken::new()));
            let _foreign = launch(&root, "foreign", Arc::new(CancelToken::new()));
            std::thread::park();
            unreachable!("the parent kills only this runtime");
        }

        // Represents the first input accepted by the new generation.
        assert!(pids(&root, "old").into_iter().all(|pid| !alive(pid)));
        for name in ["foreign", "legacy"] {
            assert!(pids(&root, name).into_iter().all(alive), "{name}");
        }
        let provider = ProviderKind::Antigravity;
        let channel = if case == "term" { 6_328_621 } else { 6_328_622 };
        let token = Arc::new(CancelToken::new());
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            Some("agy-restart-fixture".into()),
            7,
            channel + 10,
            channel + 20,
            "input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = token.turn_nonce().map(str::to_owned);
        inflight::save_inflight_state_create_new(&row).unwrap();
        let rx = launch(&root, &case, token.clone());
        let partial = match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            StreamMessage::Text { content } => content,
            message => panic!("expected partial response, got {message:?}"),
        };
        let current = pids(&root, &case);
        assert!(!child_ownership::rescan_for_test().unwrap());
        assert!(current.into_iter().all(alive));

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests();
            shared
                .restart
                .shutdown_remaining
                .store(1, std::sync::atomic::Ordering::SeqCst);
            let _handler = run_bot_spawn_sigterm_handler(&shared, provider.clone());
            if case == "term" {
                assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
            } else {
                super::super::spawns::run_bot_spawn_deferred_restart_poller(&shared, &provider);
                fs::write(root.join("restart_pending"), "nonce=i8621-test\n").unwrap();
            }
            until(|| child_ownership::owes_restart_notice(&token).then_some(()));
            until(|| current.into_iter().all(|pid| !alive(pid)).then_some(()));
            fs::write(root.join(format!("{case}.gone")), "").unwrap();
            until(|| root.join(format!("{case}.settle")).exists().then_some(()));
            let mut disk = inflight::load_inflight_state_read_only(&provider, channel).unwrap();
            assert_eq!(disk.restart_mode, Some(InflightRestartMode::DrainRestart));
            assert!(inflight::restart_mark::handoff_agy_print_restart(
                &token, &mut disk, &partial
            ));
            std::future::pending::<()>().await;
        });
        unreachable!();
    }

    struct FixtureChild(Child);
    impl Drop for FixtureChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Cleanup(Vec<(u32, crate::services::process::ProcessIdentity)>);
    impl Cleanup {
        fn track(&mut self, pid: u32) {
            self.0
                .push((pid, crate::services::process::ProcessIdentity::capture(pid)));
        }
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for (pid, identity) in self.0.drain(..) {
                crate::services::process::kill_pid_tree_if_identity_matches(pid, identity);
            }
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("runtime")).unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::write(root.join("agy"), FIXTURE).unwrap();
    fs::set_permissions(root.join("agy"), fs::Permissions::from_mode(0o700)).unwrap();
    let test = concat!(
        module_path!(),
        "::agy_print_restart_reaps_only_the_previous_local_generation"
    );
    let test = test
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(test);
    let spawn = |case: &str| {
        FixtureChild(
            Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.join("home"))
                .env("AGENTDESK_ROOT_DIR", &root)
                .env(CASE, case)
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let _legacy = FixtureChild(
        Command::new(root.join("agy"))
            .arg("--print")
            .arg("unmarked")
            .env("AGY_FIXTURE", root.join("legacy"))
            .process_group(0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut cleanup = Cleanup(Vec::new());
    cleanup.track(pids(&root, "legacy")[0]);

    let mut old_runtime = spawn("crash");
    let old = pids(&root, "old");
    let foreign = pids(&root, "foreign");
    let old_group = unsafe { libc::getpgid(old[0] as i32) };
    let foreign_group = unsafe { libc::getpgid(foreign[0] as i32) };
    assert!(old_group > 1 && foreign_group > 1 && old_group != foreign_group);
    cleanup.track(old_group as u32);
    cleanup.track(foreign_group as u32);
    old_runtime.0.kill().unwrap();
    assert!(!old_runtime.0.wait().unwrap().success());
    // A runtime death alone leaves the provider and its tool alive.
    assert!(old.into_iter().all(alive));

    let records = root.join("runtime/agy-print");
    let foreign_record = fs::read_dir(&records)
        .unwrap()
        .find_map(|entry| {
            let path = entry.unwrap().path().join("owner.json");
            let mut record: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).ok()?).unwrap();
            if record["pgid"].as_i64() == Some(i64::from(foreign_group)) {
                record["owner"]["node"] = serde_json::json!("i8621-foreign-node");
                fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
                Some(path)
            } else {
                None
            }
        })
        .expect("foreign ownership record");

    for (case, channel) in [("term", 6_328_621), ("deferred", 6_328_622)] {
        let mut runtime = spawn(case);
        let current = pids(&root, case);
        let group = unsafe { libc::getpgid(current[0] as i32) };
        if group > 1 {
            cleanup.track(group as u32);
        }
        until(|| root.join(format!("{case}.gone")).exists().then_some(()));
        assert!(
            runtime.0.try_wait().unwrap().is_none(),
            "exited before notice custody"
        );
        assert!(current.into_iter().all(|pid| !alive(pid)));
        fs::write(root.join(format!("{case}.settle")), "").unwrap();
        let exit = until(|| runtime.0.try_wait().unwrap());
        assert!(exit.success(), "{case}: {exit}");
        let path = inflight::inflight_state_path(
            &root.join("runtime").join("discord_inflight"),
            &ProviderKind::Antigravity,
            channel,
        );
        let row: InflightTurnState = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(row.full_response, "partial agy response");
        assert_eq!(row.restart_mode, Some(InflightRestartMode::DrainRestart));
        assert!(foreign_record.is_file());
        assert!(foreign.into_iter().all(alive));
        assert!(pids(&root, "legacy").into_iter().all(alive));
        assert_eq!(fs::read_dir(&records).unwrap().count(), 1);
    }
    assert!(root.join("restart_persisted.i8621-test").is_file());
}
