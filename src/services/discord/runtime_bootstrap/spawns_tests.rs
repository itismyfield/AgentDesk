use super::*;

#[tokio::test]
async fn utility_retries_held_agy_without_catching_up() {
    for (utility, expected) in [(true, &["agy"][..]), (false, &["catch_up", "agy"][..])] {
        let events = std::cell::RefCell::new(Vec::new());
        periodic_recovery_pass(
            utility,
            async || events.borrow_mut().push("catch_up"),
            async || events.borrow_mut().push("agy"),
        )
        .await;
        assert_eq!(events.into_inner(), expected);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn official_restart_records_one_handoff_for_its_turn_and_generation() {
    use crate::services::discord::restart_report::{RestartCompletionReport, RestartReportContext};

    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(temp.path());
    let _generation = runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let generation = runtime_store::load_generation();
    let root = temp.path();
    let provider = ProviderKind::Codex;
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/_defaults.sh");
    for (index, source) in ["cli", "deploy", "detached"].into_iter().enumerate() {
        let channel_id = 8_764_001 + index as u64;
        let message = (source == "cli").then_some(channel_id + 1);
        let context =
            RestartReportContext::from_bridge(provider.clone(), channel_id, message, None);
        let nonce = uuid::Uuid::new_v4().to_string();
        if source == "cli" {
            crate::cli::dcserver_restart_marker::create_quick_restart_marker_for_attempt(
                root,
                "test",
                nonce.clone(),
                Some(&context),
            )
            .unwrap();
        } else {
            let shell = |action: &str| {
                let mut command = std::process::Command::new("bash");
                command
                    .args(["-c", action, "restart-fixture"])
                    .arg(&script)
                    .arg(root)
                    .arg(&nonce)
                    .env("BASH_ENV", "/dev/null")
                    .env("AGENTDESK_REPORT_PROVIDER", provider.as_str())
                    .env("AGENTDESK_REPORT_CHANNEL_ID", channel_id.to_string());
                command
            };
            let captured = shell(r#"source "$1" && _restart_report_origin "$2""#)
                .output()
                .unwrap();
            assert!(captured.status.success());
            let origin = String::from_utf8(captured.stdout).unwrap();
            assert_eq!(origin.trim_end(), generation.to_string());
            assert!(shell(r#"source "$1" && _restart_stage_marker_identity "$2" "$3" deploy-release release fixture "$4" && _restart_link_canonical_marker "$2" "$3""#)
                .arg(origin.trim_end())
                .status()
                .unwrap()
                .success());
        }
        let shared = crate::services::discord::make_shared_data_for_tests();
        let mut guard =
            DeferredRestartCancellationGuard::new(shared, root.to_path_buf(), nonce.clone());
        for _ in 0..2 {
            assert!(commit_deferred_restart_sentinel(root, &provider, &nonce, &guard).unwrap());
        }
        guard.disarm();
        identity_safe_dispose_restart_marker(root, &nonce);

        let dir = runtime_store::discord_restart_reports_root()
            .unwrap()
            .join(provider.as_str());
        let reports = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
            .count();
        assert_eq!(reports, index + 1);
        let path = dir.join(format!("{channel_id}.{nonce}.json"));
        let report: RestartCompletionReport =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(report.attempt.as_str(), nonce);
        assert_eq!(report.generation, generation);
        assert_eq!(report.current_msg_id, message);
        assert_eq!(
            crate::cli::restart_terminal_proof::terminal_proof(root, &nonce),
            crate::cli::restart_terminal_proof::RestartTerminalProof::Persisted,
        );
    }
}

#[tokio::test]
async fn standby_marker_fences_intake_exposes_ack_and_counts_shutdown_once() {
    let registry = health::HealthRegistry::new();
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(1, Ordering::SeqCst);
    registry
        .register_standby("codex".to_string(), shared.clone())
        .await;

    let execute_started = Arc::new(tokio::sync::Notify::new());
    let execute_release = Arc::new(tokio::sync::Notify::new());
    let shared_for_worker = shared.clone();
    let started_for_worker = execute_started.clone();
    let release_for_worker = execute_release.clone();
    let worker = tokio::spawn(async move {
        let _active_tick = shared_for_worker
            .restart
            .intake_worker_lifecycle
            .try_begin_tick_for_test()
            .expect("tick admitted before restart fence");
        started_for_worker.notify_one();
        release_for_worker.notified().await;
    });
    execute_started.notified().await;

    let shared_for_prepare = shared.clone();
    let prepare = tokio::spawn(async move {
        prepare_deferred_restart(
            &shared_for_prepare,
            std::path::Path::new("/nonexistent"),
            "test-nonce".to_owned(),
        )
        .await
        .map(|(permit, mut guard)| {
            guard.disarm();
            permit
        })
    });
    while !shared.restart.shutting_down.load(Ordering::Acquire) {
        tokio::task::yield_now().await;
    }

    assert!(
        !shared.restart.restart_pending.load(Ordering::Acquire),
        "health must not acknowledge while the accepted execute future is active"
    );
    assert_eq!(
        shared.restart.shutdown_remaining.load(Ordering::Acquire),
        1,
        "the shutdown token must remain unconsumed while execute is active"
    );
    assert!(begin_deferred_restart(&shared).is_none());

    execute_release.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("accepted execute drain")
        .expect("worker join");
    let permit = tokio::time::timeout(std::time::Duration::from_secs(1), prepare)
        .await
        .expect("marker acknowledgement after execute drain")
        .expect("prepare join")
        .expect("first marker acknowledgement");

    let snapshot = serde_json::to_value(health::build_health_snapshot(&registry).await)
        .expect("serialize acknowledged standby health");
    assert_eq!(snapshot["providers"][0]["restart_pending"], true);
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));

    assert!(finish_deferred_restart(&shared, permit));
    assert_eq!(
        shared.restart.shutdown_remaining.load(Ordering::Acquire),
        0,
        "the standby provider consumes its barrier slot exactly once"
    );
}

#[tokio::test]
async fn cancellation_during_prepare_drain_drops_guard_and_restores_admission() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "prepare-await-race";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");
    let tick = shared
        .restart
        .intake_worker_lifecycle
        .try_begin_tick_for_test()
        .expect("admitted tick");
    let shared_for_prepare = shared.clone();
    let root_for_prepare = root.path().to_path_buf();
    let prepare = tokio::spawn(async move {
        prepare_deferred_restart(&shared_for_prepare, &root_for_prepare, nonce.to_owned()).await
    });
    while !shared.restart.shutting_down.load(Ordering::Acquire) {
        tokio::task::yield_now().await;
    }

    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("publish cancellation");
    std::fs::remove_file(root.path().join("restart_pending")).expect("remove request");
    drop(tick);
    assert!(prepare.await.expect("prepare join").is_none());
    assert!(
        !shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
    assert!(!shared.restart.shutting_down.load(Ordering::Acquire));
    assert!(!shared.restart.restart_pending.load(Ordering::Acquire));
    assert!(!shared.restart.shutdown_counted.load(Ordering::Acquire));
}

#[test]
fn cancellation_before_any_staging_publishes_nothing_and_rolls_back() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(1, Ordering::SeqCst);
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "rename-boundary";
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
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("cancel before the commit decision");
    assert!(
        !commit_deferred_restart_sentinel(root.path(), &ProviderKind::Codex, nonce, &guard,)
            .expect("cancellation is decided, not raised")
    );
    assert_eq!(
        std::fs::read_dir(root.path())
            .expect("runtime root listing")
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_name() != "restart_pending" && entry.file_name() != "restart_cancelled"
            })
            .count(),
        0,
        "no identity, no index, not even a tmp file is written on this path"
    );
    drop(guard);
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 1);
    assert!(
        !shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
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
fn superseded_owner_releases_slot_but_preserves_fence_for_next_nonce() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(2, Ordering::SeqCst);
    let permit = begin_deferred_restart(&shared).expect("A owns provider bookkeeping");
    assert!(!finish_deferred_restart(&shared, permit));
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 1);

    handoff_superseded_restart(&shared);

    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 2);
    assert!(!shared.restart.shutdown_counted.load(Ordering::Acquire));
    assert!(
        !shared
            .restart
            .shutdown_slot_consumed
            .load(Ordering::Acquire)
    );
    assert!(
        shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));
    shared
        .restart
        .restart_pending
        .store(true, Ordering::Release);
    assert!(shared.restart.restart_pending.load(Ordering::Acquire));
    assert!(
        begin_deferred_restart(&shared).is_some(),
        "B must be able to acquire provider bookkeeping after A supersedes"
    );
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

#[test]
fn commit_publishes_the_identity_and_derives_the_index_from_it() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "identity-publish";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");
    let mut guard =
        DeferredRestartCancellationGuard::new(shared, root.path().to_path_buf(), nonce.to_owned());

    assert!(
        commit_deferred_restart_sentinel(root.path(), &ProviderKind::Codex, nonce, &guard)
            .expect("durable commit")
    );
    guard.disarm();

    let identity = root.path().join(format!("restart_persisted.{nonce}"));
    let index = root.path().join("restart_persisted");
    let published = std::fs::read_to_string(&identity).expect("identity artifact");
    assert!(published.contains(&format!("nonce={nonce}\n")));
    if !crate::services::discord::runtime_store::PARENT_DIR_FSYNC_FLUSHES {
        assert!(!index.exists(), "no index without a parent directory flush");
        return;
    }
    assert_eq!(
        std::fs::read_to_string(&index).expect("fixed-name index"),
        published,
        "the index must carry the identity's body, not a body of its own"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(&identity).expect("identity meta").ino(),
            std::fs::metadata(&index).expect("index meta").ino(),
            "the index must be a hard link of the identity inode"
        );
    }
}

#[test]
fn an_unflushed_parent_sync_publishes_the_identity_without_an_index() {
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "identity-unflushed";
    let body = format!("nonce={nonce}\n");

    super::gateway_lease_recovery::publish_restart_terminal(root.path(), nonce, &body, false)
        .expect("the commit proceeds without a flush");

    assert_eq!(
        std::fs::read_to_string(root.path().join(format!("restart_persisted.{nonce}")))
            .expect("identity artifact"),
        body
    );
    assert!(
        !root.path().join("restart_persisted").exists(),
        "no index without a parent directory flush"
    );
    assert_eq!(committed_nonce().as_deref(), Some(nonce));
}

#[test]
fn an_unsafe_nonce_publishes_nothing_and_refuses_the_commit() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "escape/../smuggled";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");
    let mut guard =
        DeferredRestartCancellationGuard::new(shared, root.path().to_path_buf(), nonce.to_owned());

    let error = commit_deferred_restart_sentinel(root.path(), &ProviderKind::Codex, nonce, &guard)
        .expect_err("an unsafe nonce must fail closed");
    guard.disarm();

    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(
        !root.path().join("restart_persisted").exists(),
        "the fixed-name index must never be published on its own"
    );
    assert_eq!(
        std::fs::read_dir(root.path())
            .expect("runtime root listing")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name() != "restart_pending")
            .count(),
        0,
        "a refused commit leaves no artifact behind"
    );
}

#[test]
fn disposal_removes_both_of_its_own_names_and_repeats_harmlessly() {
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "dispose-own";
    let identity = root.path().join(format!("restart_pending.{nonce}"));
    std::fs::write(&identity, format!("nonce={nonce}\n")).expect("identity marker");
    std::fs::hard_link(&identity, root.path().join("restart_pending")).expect("canonical lease");

    identity_safe_dispose_restart_marker(root.path(), nonce);
    assert!(!root.path().join("restart_pending").exists());
    assert!(!identity.exists());

    std::fs::write(root.path().join("restart_pending"), "nonce=next-request\n")
        .expect("newer request");
    identity_safe_dispose_restart_marker(root.path(), nonce);
    assert_eq!(
        std::fs::read_to_string(root.path().join("restart_pending")).expect("newer request"),
        "nonce=next-request\n"
    );
}

#[test]
fn disposal_restores_a_foreign_lease_and_leaves_its_identity_alone() {
    let root = tempfile::tempdir().expect("runtime root");
    let newer = root.path().join("restart_pending.newer-request");
    std::fs::write(&newer, "nonce=newer-request\n").expect("newer identity");
    std::fs::hard_link(&newer, root.path().join("restart_pending")).expect("newer lease");

    identity_safe_dispose_restart_marker(root.path(), "stale-request");

    assert_eq!(
        std::fs::read_to_string(root.path().join("restart_pending")).expect("restored lease"),
        "nonce=newer-request\n"
    );
    assert!(
        newer.exists(),
        "a foreign identity name is never ours to take"
    );
}

use super::super::commit_latch::CHILD_ENV as COMMIT_LATCH_CHILD_ENV;

#[test]
fn a_committed_restart_survives_late_cancellation_in_a_dedicated_process() {
    let test_name = "services::discord::runtime_bootstrap::spawns::tests::commit_latch_child";
    let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", test_name])
        .env(COMMIT_LATCH_CHILD_ENV, "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn isolated commit latch test");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("poll commit latch child") {
            let output = child.wait_with_output().unwrap();
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(
                status.success() && text.contains("1 passed; 0 failed"),
                "{text}"
            );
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
    let other = std::thread::spawn(move || {
        assert_eq!(committed_nonce().as_deref(), Some(nonce));
        assert!(!latch_commit("a-later-nonce"), "the latch is one-shot");
        assert_eq!(committed_nonce().as_deref(), Some(nonce));
    });
    crate::test_support::wait::join_within(other, crate::test_support::wait::WAIT_CAP);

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
fn an_absent_latch_defers_to_the_identity_artifact_before_rolling_back() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(1, Ordering::SeqCst);
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "preempted-before-the-latch";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("cancellation racing the commit");
    assert_ne!(
        committed_nonce().as_deref(),
        Some(nonce),
        "the window under test is exactly an unset latch"
    );

    std::fs::write(
        root.path().join("restart_persisted"),
        format!("nonce={nonce}\n"),
    )
    .expect("legacy fixed-name index with no identity beside it");
    let permit = begin_deferred_restart(&shared).expect("restart permit");
    assert!(finish_deferred_restart(&shared, permit));
    drop(DeferredRestartCancellationGuard::new(
        shared.clone(),
        root.path().to_path_buf(),
        nonce.to_owned(),
    ));
    assert!(
        !shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test(),
        "a legacy index is not our commit"
    );
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 1);

    std::fs::write(
        root.path().join(format!("restart_persisted.{nonce}")),
        format!("nonce={nonce}\n"),
    )
    .expect("identity artifact from the preempted task");
    let permit = begin_deferred_restart(&shared).expect("restart permit after rollback");
    assert!(finish_deferred_restart(&shared, permit));
    drop(DeferredRestartCancellationGuard::new(
        shared.clone(),
        root.path().to_path_buf(),
        nonce.to_owned(),
    ));
    assert!(
        shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test(),
        "a committed identity must not be unfenced by a late cancellation"
    );
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 0);
}

#[test]
fn a_commit_under_another_nonce_forbids_this_ones_rollback() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(1, Ordering::SeqCst);
    let root = tempfile::tempdir().expect("runtime root");
    let nonce = "not-the-latched-nonce";
    std::fs::write(
        root.path().join("restart_pending"),
        format!("nonce={nonce}\n"),
    )
    .expect("restart request");
    std::fs::write(
        root.path().join("restart_cancelled"),
        format!("nonce={nonce}\n"),
    )
    .expect("cancellation for this request");
    assert!(
        latch_commit("a-different-request"),
        "the twin latch takes this thread's only commit"
    );
    assert_ne!(committed_nonce().as_deref(), Some(nonce));
    assert_eq!(
        terminal_proof(root.path(), nonce),
        TerminalProof::Absent,
        "this request published no identity artifact of its own"
    );

    let permit = begin_deferred_restart(&shared).expect("restart permit");
    assert!(finish_deferred_restart(&shared, permit));
    drop(DeferredRestartCancellationGuard::new(
        shared.clone(),
        root.path().to_path_buf(),
        nonce.to_owned(),
    ));

    assert!(
        shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test(),
        "a process that committed under any nonce must not be unfenced"
    );
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 0);
}

#[tokio::test]
async fn cancellation_restores_admission_health_and_consumed_barrier_slot() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    shared.restart.shutdown_remaining.store(2, Ordering::SeqCst);

    let permit = prepare_deferred_restart(
        &shared,
        std::path::Path::new("/nonexistent"),
        "test-nonce".to_owned(),
    )
    .await
    .map(|(permit, mut guard)| {
        guard.disarm();
        permit
    })
    .expect("first restart permit");
    assert!(!finish_deferred_restart(&shared, permit));
    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 1);
    assert!(
        shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
    assert!(shared.restart.shutting_down.load(Ordering::Acquire));
    assert!(shared.restart.restart_pending.load(Ordering::Acquire));

    rollback_deferred_restart(&shared);

    assert_eq!(shared.restart.shutdown_remaining.load(Ordering::Acquire), 2);
    assert!(
        !shared
            .restart
            .intake_worker_lifecycle
            .admission_is_fenced_for_test()
    );
    assert!(!shared.restart.shutting_down.load(Ordering::Acquire));
    assert!(!shared.restart.restart_pending.load(Ordering::Acquire));
    assert!(!shared.restart.shutdown_counted.load(Ordering::Acquire));

    let second_permit = prepare_deferred_restart(
        &shared,
        std::path::Path::new("/nonexistent"),
        "test-nonce".to_owned(),
    )
    .await
    .map(|(permit, mut guard)| {
        guard.disarm();
        permit
    })
    .expect("restart permit after cancellation");
    assert!(!finish_deferred_restart(&shared, second_permit));
    assert_eq!(
        shared.restart.shutdown_remaining.load(Ordering::Acquire),
        1,
        "a new request consumes exactly one restored barrier slot"
    );
}

#[tokio::test]
async fn overlapping_provider_gc_retires_each_unused_thread_once_without_refusal_pg() {
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg;
    use crate::services::tui_o::store::thread_children::ChildStore;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use futures::future::BoxFuture;
    use std::collections::BTreeSet;

    #[derive(Default)]
    struct Children {
        retired: std::sync::Mutex<BTreeSet<u64>>,
        refused: std::sync::atomic::AtomicUsize,
    }

    impl ChildStore for Children {
        type Pinned = u64;

        fn pin(&self, _: u64) -> Option<u64> {
            None
        }

        fn pin_unused(&self) -> Vec<(u64, u64)> {
            vec![(101, 101), (102, 102)]
        }

        fn retire<'a>(
            &'a self,
            thread: u64,
            successor: BoxFuture<'a, Result<bool, String>>,
        ) -> BoxFuture<'a, Result<(), String>> {
            Box::pin(async move {
                if successor.await? || !self.retired.lock().unwrap().insert(thread) {
                    self.refused.fetch_add(1, Ordering::SeqCst);
                    return Err("stale retirement".into());
                }
                Ok(())
            })
        }
    }

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let children = Arc::new(Children::default());
    let (done, mut results) = tokio::sync::mpsc::unbounded_channel();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let (pool, children, done) = (pool.clone(), children.clone(), done.clone());
        spawn_session_gc_once(async move {
            gc_stale_thread_sessions_pg(&pool, &*children).await;
            done.send(provider).unwrap();
        });
    }
    drop(done);
    await_within(results.recv(), WAIT_CAP).await.unwrap();
    while await_within(results.recv(), WAIT_CAP).await.is_some() {}
    assert_eq!(
        *children.retired.lock().unwrap(),
        BTreeSet::from([101, 102])
    );
    assert_eq!(children.refused.load(Ordering::SeqCst), 0);
    pool.close().await;
}

#[tokio::test(flavor = "current_thread")]
async fn intake_worker_processes_waiting_input_after_a_cancelled_restart_pg() {
    use crate::db::intake_outbox::owner_fence_pg_tests::{seed, snapshot};
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::krx_services_tests::intake_worker_executor_tests::{PORT, execute_intake_turn_core};
    use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
    use crate::services::cluster::intake_worker::{
        IntakeTurnFuture, IntakeTurnPort, IntakeWorkerConfig, WorkerTurn, run_intake_worker_loop,
        test_executor,
    };
    use crate::test_support::wait::{WAIT_CAP, poll_within};

    fn execute<'a>(
        http: &'a Arc<serenity::http::Http>,
        shared: &'a Arc<SharedData>,
        token: &'a str,
        turn: WorkerTurn,
        uploads: PendingUploads,
    ) -> IntakeTurnFuture<'a> {
        Box::pin(async move {
            execute_intake_turn_core(http, shared, token, turn.into_request()?, uploads).await
        })
    }

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (_registry, shared) = health::owner_runtime_for_tests::registered("claude").await;
    let recorder = test_executor::record();
    let mut worker = tokio::spawn(run_intake_worker_loop(
        pool.clone(),
        shared.clone(),
        "fence-worker".into(),
        "claude".into(),
        "token".into(),
        (IntakeWorkerConfig::default(), futures::stream::pending()),
        IntakeTurnPort {
            execute,
            resolve_runtime: PORT.resolve_runtime,
        },
    ));

    let root = tempfile::tempdir().unwrap();
    let request = "nonce=cancelled-deploy\n";
    std::fs::write(root.path().join("restart_pending"), request).unwrap();
    let restart = prepare_deferred_restart(&shared, root.path(), "cancelled-deploy".into())
        .await
        .expect("restart begins");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), &mut worker).await;
    std::fs::write(root.path().join("restart_cancelled"), request).unwrap();
    std::fs::remove_file(root.path().join("restart_pending")).unwrap();
    drop(restart);

    let channel = 93_070_001;
    let row = seed(&pool, &channel.to_string(), "pending", true).await;
    poll_within(
        async || {
            let status = snapshot(&pool, row).await["status"].clone();
            if status == "done" {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            Err(format!("waiting input is {status}"))
        },
        WAIT_CAP,
        "input waiting after a cancelled restart",
    )
    .await
    .unwrap();
    assert_eq!(recorder.channels(), [channel]);
    worker.abort();
    pool.close().await;
    db.drop().await;
}
