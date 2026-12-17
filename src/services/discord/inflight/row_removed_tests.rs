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
