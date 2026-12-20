use super::*;

const CHANNEL: u64 = 7787992;
fn seed() -> (std::path::PathBuf, InflightTurnState) {
    let root = inflight_runtime_root().unwrap();
    let path = inflight_state_path(&root, &ProviderKind::Claude, CHANNEL);
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        CHANNEL,
        Some("fixture".into()),
        7,
        7787001,
        900001,
        "original".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = Some("birth-one".into());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
    (path, row)
}
#[tokio::test]
async fn removal_before_wait_is_latched_and_duplicates_cannot_add_wakes() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (path, row) = seed();
    let observed = watch(&ProviderKind::Claude, CHANNEL).unwrap().unwrap();
    let signal = observed.0.clone();
    unlink(&path, || fs::remove_file(&path)).unwrap();
    removed(&path, Some(InflightEpisodePin::from_state(&row)));
    assert!(signal.removed.load(Ordering::Acquire));
    observed.removed().await;
    // The single permit is consumed; a duplicate does not leave another one behind.
    assert!(
        tokio::time::timeout(std::time::Duration::ZERO, signal.ready.notified())
            .await
            .is_err()
    );
}

#[test]
fn mismatch_io_protected_and_other_birth_keep_notification_pending() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (path, mut row) = seed();
    let observed = watch(&ProviderKind::Claude, CHANNEL).unwrap().unwrap();
    let mut other = row.clone();
    other.turn_nonce = Some("successor".into());
    assert_ne!(
        crate::services::discord::inflight::clear_inflight_state_for_snapshot(
            &ProviderKind::Claude,
            &other
        ),
        GuardedClearOutcome::Cleared
    );
    assert!(!observed.0.removed.load(Ordering::Acquire));
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(unlink(&path, || fs::remove_file(&path)).is_err());
    assert!(!observed.0.removed.load(Ordering::Acquire));
    fs::remove_dir(&path).unwrap();
    row.turn_nonce = Some("other".into());
    fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
    unlink(&path, || fs::remove_file(&path)).unwrap();
    assert!(!observed.0.removed.load(Ordering::Acquire));
}

#[test]
fn watchdog_accepts_only_prior_tmux_drain_with_an_identified_turn() {
    use crate::services::discord::runtime_store::set_process_generation_for_tests;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (_, mut row) = seed();
    row.tmux_session_name = Some("watchdog-pane".into());
    row.tmux_execution_nonce = Some("watchdog-execution".into());
    row.restart_mode = Some(InflightRestartMode::DrainRestart);
    set_process_generation_for_tests(Some(6));
    let results = [(5, 7), (6, 7), (0, 7), (5, 0)].map(|(generation, message)| {
        row.restart_generation = Some(generation);
        row.user_msg_id = message;
        row.watchdog_may_settle_restart()
    });
    set_process_generation_for_tests(None);
    assert_eq!(results, [true, false, false, false]);
}

#[test]
fn projection_lookup_reads_only_the_rows_namespace() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (path, mut row) = seed();
    row.born_generation = 1;
    row.session_key = Some("claude/owner/test-host:recorded".into());
    let parent = path.ancestors().nth(3).unwrap().join("native-settlement");
    let wrong = parent.join("claude~foreign");
    fs::create_dir_all(&wrong).unwrap();
    fs::write(wrong.join(format!("{CHANNEL}.json")), b"unrelated").unwrap();
    assert!(matches!(claims_native_projection(&path, &row), Ok(false)));
    let exact = parent.join("claude~owner");
    fs::create_dir_all(&exact).unwrap();
    fs::write(exact.join(format!("{CHANNEL}.json")), b"unconfirmed").unwrap();
    assert!(claims_native_projection(&path, &row).is_err());
}

#[test]
fn interrupted_genesis_projection_has_no_owned_episode_after_owner_exits() {
    use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let (path, mut row) = seed();
    row.born_generation = 1;
    row.session_key = Some("claude/owner/test-host:recorded".into());
    let runtime = path.ancestors().nth(3).unwrap().canonicalize().unwrap();
    let root = runtime.parent().unwrap();
    let singleton = adk_runtime::services::dcserver_singleton::acquire_for_tests(root).unwrap();
    let activation = ActivationRoot::activate(&singleton, root, "claude/owner", || Ok(())).unwrap();
    let owner = activation.open(CHANNEL).unwrap();
    let dir = runtime.join("native-settlement/claude~owner");
    fs::remove_file(dir.join(format!("{CHANNEL}.active"))).unwrap();
    assert!(claims_native_projection(&path, &row).is_err());
    drop(owner);
    assert!(matches!(claims_native_projection(&path, &row), Ok(false)));
    fs::write(dir.join(format!("{CHANNEL}.json")), b"corrupt").unwrap();
    assert!(claims_native_projection(&path, &row).is_err());
}

#[tokio::test]
async fn canonical_removal_wakes_waiters_registered_through_a_symlink() {
    let fixture = tempfile::tempdir().unwrap();
    let real = fixture.path().join("real");
    let alias = fixture.path().join("alias");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(&alias);
    let provider = ProviderKind::Claude;
    for (channel, notify_alias) in [(7_787_993, false), (7_787_994, true)] {
        let path = inflight_state_path(&inflight_runtime_root().unwrap(), &provider, channel);
        let mut row = InflightTurnState::new(
            provider.clone(),
            channel,
            Some("fixture".into()),
            7,
            8,
            9,
            "body".into(),
            None,
            None,
            None,
            None,
            0,
        );
        row.turn_nonce = Some("fixture-episode".into());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec(&row).unwrap()).unwrap();
        assert!(path.starts_with(&alias));
        let canonical = path.canonicalize().unwrap();
        assert_ne!(canonical, path);
        let observed = watch(&provider, channel).unwrap().unwrap();
        let mut wake = when_channel_row_clears(&provider, channel, || path.is_file()).unwrap();
        assert!(matches!(
            wake.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        let pin = InflightEpisodePin::from_state(&row);
        fs::rename(&canonical, canonical.with_extension("retired")).unwrap();
        assert!(!canonical.exists());
        let notified_path = if notify_alias { &path } else { &canonical };
        removed(notified_path, Some(pin));
        assert!(wake.try_recv().is_ok());
        assert!(observed.0.removed.load(Ordering::Acquire));
        observed.removed().await;
    }
}
