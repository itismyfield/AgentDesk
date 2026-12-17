use super::*;

#[test]
fn durable_process_crash_keeps_prepublication_marker() {
    const STAGES: [&str; 6] = [
        "marker_sync",
        "candidate_sync",
        "before_rename",
        "after_rename",
        "parent_sync",
        "before_marker_clear",
    ];
    const ROOT: &str = "ADK_DURABLE_CRASH_TEST_ROOT";
    const STAGE: &str = "ADK_DURABLE_CRASH_TEST_STAGE";
    if let Some(root) = std::env::var_os(ROOT) {
        let requested = std::env::var(STAGE).unwrap();
        let stage = STAGES
            .into_iter()
            .find(|stage| *stage == requested)
            .unwrap();
        CRASH.with(|crash| crash.set(Some(stage)));
        let store = Directory(Some(root.into()));
        let name = key(&"process-crash").unwrap();
        let _ = store.change(&name, |_| Ok(b"new".to_vec()));
        panic!("durable_crash_checkpoint_was_not_reached_contract");
    }
    for stage in STAGES {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("records");
        let store = Directory(Some(root.clone()));
        let name = key(&"process-crash").unwrap();
        store.change(&name, |_| Ok(b"old".to_vec())).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "services::session_host::herdr::policy::durable::tests::durable_process_crash_keeps_prepublication_marker",
            ])
            .env(ROOT, &root)
            .env(STAGE, stage)
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(86),
            "durable_real_process_crash_checkpoint_contract: {stage}"
        );
        assert!(
            Directory(Some(root)).read(&name).is_err(),
            "durable_crash_does_not_run_returned_error_cleanup_contract: {stage}"
        );
        assert_eq!(
            fs::read(store.path(&name, "json").unwrap()).unwrap(),
            if ["marker_sync", "candidate_sync", "before_rename"].contains(&stage) {
                b"old"
            } else {
                b"new"
            }
        );
    }
}

#[test]
fn durable_existing_snapshot_permissions_and_nonregular_paths_are_not_missing() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let store = Directory(Some(temp.path().join("records")));
    let name = key(&"private").unwrap();
    store.change(&name, |_| Ok(b"committed".to_vec())).unwrap();
    let path = store.path(&name, "json").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let failure = store.read(&name).unwrap_err();
    assert!(
        failure.contains("0600")
            && failure.contains(&path.display().to_string())
            && failure.contains("restart"),
        "durable_loaded_permissions_are_verified_contract: {failure}"
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(store.read(&name).unwrap().unwrap(), b"committed");
    let other = key(&"symlink").unwrap();
    std::os::unix::fs::symlink(&path, store.path(&other, "json").unwrap()).unwrap();
    assert!(
        store.read(&other).is_err(),
        "durable_symlink_snapshot_never_loaded_contract"
    );
    fs::set_permissions(store.0.as_ref().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        store.read(&name).is_err(),
        "durable_loaded_directory_permissions_contract"
    );

    let actual = temp.path().join("actual");
    fs::create_dir(&actual).unwrap();
    fs::set_permissions(&actual, fs::Permissions::from_mode(0o700)).unwrap();
    let logical = temp.path().join("linked-store");
    std::os::unix::fs::symlink(&actual, &logical).unwrap();
    let linked = Directory(Some(logical.clone()));
    assert!(linked.read(&name).is_err());
    assert!(linked.keys().is_err());
    assert!(linked.change(&name, |_| Ok(b"untrusted".to_vec())).is_err());
    assert!(fs::read_dir(&actual).unwrap().next().is_none());
    assert_eq!(fs::read_link(logical).unwrap(), actual);
}
