//! Tests for `spawns`.
//!
//! Split out of `spawns.rs` (#4735): the restart persistence barrier and
//! cancellation Drop-guard coverage pushed the file past the 700-LoC
//! namespace cap. Production logic is unchanged; only these tests moved.

use super::*;

#[cfg(unix)]
pub(in crate::services::discord) async fn carried_restart_marked(provider: &ProviderKind) -> bool {
    super::deferred_restart_marked(provider).await
}

fn deferred_row(provider: &ProviderKind, channel: u64) -> std::path::PathBuf {
    let state = InflightTurnState::new(
        provider.clone(),
        channel,
        None,
        7,
        channel + 1,
        channel + 2,
        "deferred".into(),
        None,
        None,
        None,
        None,
        0,
    );
    inflight::save_inflight_state_create_new(&state).unwrap();
    inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        provider,
        channel,
    )
}

fn deferred_row_marked(path: &std::path::Path) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<InflightTurnState>(&bytes).ok())
        .is_some_and(|row| {
            row.restart_mode == Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart)
        })
}

/// Drives paused time while the poller's blocking marking pass runs in real time.
async fn wait_for_deferred(mut done: impl FnMut() -> bool) {
    for _ in 0..3_000 {
        if done() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("deferred restart poller never reached the expected state");
}

#[test]
fn cancellation_before_durable_commit_rolls_back_but_after_commit_stays_committed() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(1, Ordering::SeqCst);
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "commit-boundary";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");

    let _permit = begin_deferred_restart(&shared).expect("restart permit");
    let guard = DeferredRestartCancellationGuard::new(
        shared.clone(),
        root.path().to_path_buf(),
        nonce.to_owned(),
    );
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("cancel before commit");
    assert!(
        guard.cancelled(),
        "commit boundary rejects pre-commit cancellation"
    );
    drop(guard);
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 1);
    assert!(
        !shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );

    std::fs::remove_file(root.path().join("restart_cancelled")).expect("clear cancellation");
    let permit = begin_deferred_restart(&shared).expect("new restart permit");
    let mut guard = DeferredRestartCancellationGuard::new(
        shared.clone(),
        root.path().to_path_buf(),
        nonce.to_owned(),
    );
    assert!(finish_deferred_restart(&shared, permit));
    std::fs::write(
        root.path().join("restart_persisted"),
        format!("nonce={nonce}\n"),
    )
    .expect("durable sentinel");
    guard.disarm();
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("late cancellation");
    drop(guard);
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 0);
    assert!(
        shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));
}

#[test]
fn stale_nonce_cannot_commit_persistence_or_remove_newer_marker() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let root = tempfile::tempdir().expect("runtime root");
    std::fs::write(
        root.path().join("restart_pending"),
        "nonce=deploy-b\nsource=deploy\n",
    )
    .expect("new owner marker");
    let guard = DeferredRestartCancellationGuard::new(
        shared,
        root.path().to_path_buf(),
        "promotion-a".to_string(),
    );

    assert!(
        !commit_deferred_restart_sentinel(
            root.path(),
            &ProviderKind::Codex,
            "promotion-a",
            &guard,
        )
        .expect("stale commit check")
    );
    assert!(!root.path().join("restart_persisted").exists());
    assert_eq!(
        std::fs::read_to_string(root.path().join("restart_pending")).expect("new marker survives"),
        "nonce=deploy-b\nsource=deploy\n"
    );
}

const COMMIT_LATCH_CHILD_ENV: &str = "AGENTDESK_RESTART_COMMIT_LATCH_CHILD";

/// #5254 D4④ (§9 S2 required gate): run the real commit path in a process of its
/// own, so the latch is exercised end-to-end with nothing else in the binary
/// sharing it. What this cannot show is the production *storage*: a test binary
/// compiles the thread-local twin of the cell (`runtime_bootstrap.rs`), so the
/// `cfg(not(test))` branch is not exercised here.
#[test]
fn a_committed_restart_survives_late_cancellation_in_a_dedicated_process() {
    let test_name = concat!(
        "services::discord::runtime_bootstrap::spawns::tests::",
        "commit_latch_child"
    );
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", test_name, "--nocapture"])
        .env(COMMIT_LATCH_CHILD_ENV, "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn isolated commit latch test");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("poll commit latch child") {
            assert!(status.success(), "isolated commit latch child failed");
            return;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().expect("kill stuck commit latch child");
            let _ = child.wait();
            panic!("the commit latch child must reach its assertions");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn commit_latch_child() {
    if std::env::var(COMMIT_LATCH_CHILD_ENV).is_err() {
        return;
    }
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(1, Ordering::SeqCst);
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "latched-commit";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");
    let permit = begin_deferred_restart(&shared).expect("restart permit");
    assert!(finish_deferred_restart(&shared, permit));
    let guard = DeferredRestartCancellationGuard::new(
        shared.clone(),
        root.path().to_path_buf(),
        nonce.to_owned(),
    );

    assert!(
        commit_deferred_restart_sentinel(root.path(), &ProviderKind::Codex, nonce, &guard)
            .expect("durable commit")
    );
    assert_eq!(committed_nonce().as_deref(), Some(nonce));
    assert!(!latch_commit("a-later-nonce"), "the latch is one-shot");
    assert_eq!(committed_nonce().as_deref(), Some(nonce));

    // Cancellation published after the point of no return. The guard is still
    // armed; the latch is the fast path and the identity artifact is the
    // authority behind it (§E8.1).
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("late cancellation");
    drop(guard);

    assert!(
        shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 0);
}

#[test]
fn t4_retry_interval_parse_contract() {
    for raw in [
        None,
        Some(""),
        Some("abc"),
        Some("-5"),
        Some("99999999999999999999"),
    ] {
        assert_eq!(
            queue_exit_clear_retry_interval_from(raw),
            Some(std::time::Duration::from_secs(600))
        );
    }
    assert_eq!(queue_exit_clear_retry_interval_from(Some("0")), None);
    for (raw, seconds) in [("1", 30), ("29", 30), ("30", 30), ("31", 31), ("600", 600)] {
        assert_eq!(
            queue_exit_clear_retry_interval_from(Some(raw)),
            Some(std::time::Duration::from_secs(seconds))
        );
    }
}
