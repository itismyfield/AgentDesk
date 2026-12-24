use super::*;
use crate::services::discord::runtime_bootstrap::test_fixture::queued_intervention as item;

use crate::services::turn_orchestrator::QueuePersistenceContext;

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
        "the final save did not run"
    );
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

#[tokio::test]
async fn c2_sigterm_persists_initial_and_final_queue_and_checkpoint() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Codex;
    let legacy = ChannelId::new(6_325_591);
    shared
        .mailboxes
        .handle(legacy)
        .replace_queue(
            vec![item(legacy.get() + 10, "shutdown input")],
            QueuePersistenceContext::new(&provider, &shared.token_hash, None),
        )
        .await;
    shared.last_message_ids.insert(legacy, legacy.get() + 30);
    let queue_path = |channel: ChannelId| {
        runtime_store::runtime_root().unwrap().join(format!(
            "discord_pending_queue/codex/{}/{}.json",
            shared.token_hash,
            channel.get()
        ))
    };
    let checkpoint = runtime_store::last_message_root()
        .unwrap()
        .join("codex")
        .join(format!("{}.txt", legacy.get()));
    std::fs::remove_file(queue_path(legacy)).unwrap();

    let drains = persist_sigterm_state(&shared, &provider, || {
        assert!(
            queue_path(legacy).exists(),
            "initial queue snapshot missing"
        );
        assert_eq!(
            std::fs::read_to_string(&checkpoint).unwrap().trim(),
            (legacy.get() + 30).to_string()
        );
        std::fs::remove_file(queue_path(legacy)).unwrap();
        shared.last_message_ids.insert(legacy, legacy.get() + 31);
        assert!(
            !queue_path(legacy).exists(),
            "final snapshot ran before the second drain"
        );
    })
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
