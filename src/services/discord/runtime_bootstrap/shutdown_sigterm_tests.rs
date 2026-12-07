use super::*;
use crate::domain::lifecycle::InflightRestartMode;

#[cfg(unix)]
#[tokio::test]
async fn real_sigterm_persists_state_and_settles_active_agy_before_exit() {
    assert_recorded_agy_shutdown(
        "real_sigterm_persists_state_and_settles_active_agy_before_exit",
        None,
        false,
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_restart_settles_active_agy_before_publishing_receipt() {
    assert_recorded_agy_shutdown(
        "deferred_restart_settles_active_agy_before_publishing_receipt",
        Some("agy-deferred-restart"),
        false,
    )
    .await;
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_restart_receipt_failure_reopens_agy_admission() {
    assert_recorded_agy_shutdown(
        "deferred_restart_receipt_failure_reopens_agy_admission",
        Some("agy-restart-receipt-failure"),
        true,
    )
    .await;
}

#[cfg(unix)]
async fn assert_recorded_agy_shutdown(
    test_name: &str,
    restart_nonce: Option<&str>,
    fail_receipt: bool,
) {
    use crate::services::dcserver_singleton::Singleton;
    use crate::services::process::{ProcessIdentity, kill_pid_tree_if_identity_matches};
    use crate::services::provider_auth_profile::ProviderAuthOverlay;
    use crate::services::stream_json_cli::{
        ConfiguredToolPolicy, ProviderTurnRequest, child_ownership, dialects::agy,
    };
    use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool};
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
    use std::os::unix::fs::PermissionsExt;
    use std::{
        fs,
        num::NonZeroU64,
        path::{Path, PathBuf},
        process::Stdio,
        sync::atomic::Ordering,
        time::Duration,
    };

    const MARKER: &str = "I3A_B2B_REAL_PROVIDER_SIGTERM";
    const CHANNEL: u64 = 6_325_811;
    const READY: &str = "agy-ready";

    fn live_members(group: i32) -> Vec<u32> {
        let output = std::process::Command::new("/bin/ps")
            .args(["-ax", "-o", "pid=,pgid=,stat="])
            .output()
            .unwrap();
        assert!(output.status.success());
        let group = group.to_string();
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?;
                let pgid = fields.next()?;
                let state = fields.next()?;
                (pgid == group && !state.starts_with('Z')).then(|| pid.parse().unwrap())
            })
            .collect()
    }

    struct Cleanup(Vec<(u32, ProcessIdentity)>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for (pid, identity) in self.0.drain(..) {
                kill_pid_tree_if_identity_matches(pid, identity);
            }
        }
    }

    fn run_turn(root: PathBuf, message: u64) {
        let mut spool = AgySpool::reserve(
            &root,
            AgyReservation {
                destination: CHANNEL,
                logical_channel: CHANNEL,
                message,
                nonce: uuid::Uuid::new_v4(),
                session_key: "discord:sigterm",
                writer_generation: NonZeroU64::MIN,
                resume: None,
            },
        )
        .unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        agy::execute_recorded(
            ProviderTurnRequest {
                provider: ProviderKind::Antigravity,
                prompt: "shutdown fixture turn".into(),
                system_prompt: None,
                tool_policy: ConfiguredToolPolicy::for_new_stream_json_provider(),
                model: None,
                reasoning_effort: None,
                working_directory: root,
                session: None,
                timeout: Duration::ZERO,
                cancel: None,
                auth_overlay: ProviderAuthOverlay::default_for(ProviderKind::Antigravity),
            },
            tx,
            &mut spool,
        )
        .unwrap();
    }

    fn committed_terminal(root: &Path, message: u64) -> serde_json::Value {
        let spool = root.join(format!("o_store/{CHANNEL}/agy/v1/{message}"));
        let checkpoint: serde_json::Value =
            serde_json::from_slice(&fs::read(spool.join("committed.json")).unwrap()).unwrap();
        let segment = fs::read(spool.join(checkpoint["segment"].as_str().unwrap())).unwrap();
        let committed = &segment[..checkpoint["committed_bytes"].as_u64().unwrap() as usize];
        serde_json::Deserializer::from_slice(committed)
            .into_iter::<serde_json::Value>()
            .last()
            .unwrap()
            .unwrap()
    }

    if std::env::var_os(MARKER).is_some() {
        let _environment = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = std::env::current_dir().unwrap();
        let singleton = Singleton::acquire(Some(&root)).unwrap();
        child_ownership::initialize(Some(&root), singleton.recovery_root().as_ref());

        let shared = crate::services::discord::make_shared_data_for_tests_with_barrier(
            None,
            Arc::new(std::sync::atomic::AtomicUsize::new(1)),
        );
        shared
            .last_message_ids
            .insert(ChannelId::new(CHANNEL), CHANNEL + 1);
        let checkpoint = runtime_store::last_message_root()
            .unwrap()
            .join("claude")
            .join(format!("{CHANNEL}.txt"));
        fs::write(
            root.join("checkpoint-path"),
            checkpoint.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        if restart_nonce.is_some() {
            super::super::spawns::run_bot_spawn_deferred_restart_poller(
                &shared,
                &ProviderKind::Claude,
            );
        } else {
            let _handler = run_bot_spawn_sigterm_handler(&shared, ProviderKind::Claude);
        }
        let turn_root = root.clone();
        let turn = tokio::task::spawn_blocking(move || run_turn(turn_root, CHANNEL + 1));
        if fail_receipt {
            await_within(turn, WAIT_CAP).await.unwrap();
            poll_within(
                async || {
                    (!shared.restart.restart_pending.load(Ordering::Acquire)
                        && shared.restart.shutdown_remaining.load(Ordering::Acquire) == 1)
                        .then_some(())
                        .ok_or_else(|| "restart rollback pending".to_owned())
                },
                WAIT_CAP,
                "deferred restart rollback",
            )
            .await
            .unwrap();
            assert!(!root.join("restart_persisted").exists());
            await_within(
                tokio::task::spawn_blocking(move || run_turn(root, CHANNEL + 2)),
                WAIT_CAP,
            )
            .await
            .unwrap();
            return;
        }
        std::future::pending::<()>().await;
        unreachable!();
    }

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::create_dir(root.join("runtime")).unwrap();
    let executable = root.join("agy");
    fs::write(
        &executable,
        r#"#!/bin/sh
if [ "$1" = --version ]; then
    printf 'agy 1.0.0\n'
    exit 0
fi
if [ -f agy-ready ]; then
    printf '%s\n' '{"event":"init","conversation_id":"c1c2e570-1f0e-466a-aa13-6aa3dbf604cb"}'
    printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","conversation_id":"c1c2e570-1f0e-466a-aa13-6aa3dbf604cb","response":"after rollback"}}'
    exit 0
fi
/bin/sleep 120 &
printf '%s\n' "$$" > agy-ready.pending
/bin/mv agy-ready.pending agy-ready
wait
"#,
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::join_paths([
        root.as_path(),
        std::path::Path::new("/usr/bin"),
        std::path::Path::new("/bin"),
    ])
    .unwrap();
    let selector = format!("{}::{test_name}", module_path!());
    let selector = selector
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(&selector);
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&root)
        .env_clear()
        .env("PATH", path)
        .env("HOME", root.join("home"))
        .env("TMPDIR", &root)
        .env("AGENTDESK_ROOT_DIR", &root)
        .env(MARKER, "1")
        .args(["--exact", selector, "--nocapture", "--test-threads=1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = poll_within(
        async || {
            assert!(
                child.try_wait().unwrap().is_none(),
                "SIGTERM fixture exited before admission"
            );
            fs::read_to_string(root.join(READY))
                .map_err(|error| error.to_string())
                .map(|pid| pid.trim().parse().unwrap())
        },
        WAIT_CAP,
        "active agy print",
    )
    .await
    .unwrap();
    let group = unsafe { libc::getpgid(pid) };
    assert!(group > 1);
    let members = live_members(group);
    let _cleanup = Cleanup(
        members
            .iter()
            .map(|&pid| (pid, ProcessIdentity::capture(pid)))
            .collect(),
    );
    assert!(members.len() >= 3, "guardian, agy, and tool must be live");
    let assert_settled = || {
        assert!(
            live_members(group).is_empty(),
            "agy group survived shutdown"
        );
        let terminal = committed_terminal(&root, CHANNEL + 1);
        assert_eq!(terminal["kind"], "failed");
        assert_eq!(terminal["data"]["reason"], "cancelled");
    };
    if let Some(nonce) = restart_nonce {
        let receipt_path = root.join(format!("restart_persisted.{nonce}"));
        if fail_receipt {
            fs::create_dir(&receipt_path).unwrap();
        }
        let request = root.join(format!("restart_pending.{nonce}"));
        fs::write(&request, format!("nonce={nonce}\n")).unwrap();
        fs::hard_link(request, root.join("restart_pending")).unwrap();

        if !fail_receipt {
            let receipt = poll_within(
                async || fs::read_to_string(&receipt_path).map_err(|error| error.to_string()),
                WAIT_CAP,
                "deferred restart receipt",
            )
            .await
            .unwrap();
            assert_eq!(
                receipt.lines().next(),
                Some(format!("nonce={nonce}").as_str())
            );
            assert_settled();
        }
    } else {
        assert_eq!(
            unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) },
            0
        );
    }
    let output = await_within(child.wait_with_output(), WAIT_CAP)
        .await
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    if restart_nonce.is_none() || fail_receipt {
        assert_settled();
    }
    if fail_receipt {
        let nonce = restart_nonce.unwrap();
        assert!(root.join(format!("restart_persisted.{nonce}")).is_dir());
        assert!(!root.join("restart_persisted").exists());
        assert_eq!(committed_terminal(&root, CHANNEL + 2)["kind"], "done");
    }

    let checkpoint =
        std::path::PathBuf::from(fs::read_to_string(root.join("checkpoint-path")).unwrap());
    assert!(checkpoint.starts_with(&root));
    assert_eq!(
        fs::read_to_string(checkpoint).unwrap().trim(),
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

/// An injected signal leaves the process-wide SIGTERM disposition and mark alone. Only a delivered
/// signal persists state and takes its slot. A child process isolates the global state.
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
        .stderr(std::process::Stdio::inherit())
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
        assert!(
            !*super::super::boot_sigterm::watch().borrow(),
            "delivered={delivered}: the process-wide SIGTERM mark was set"
        );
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
