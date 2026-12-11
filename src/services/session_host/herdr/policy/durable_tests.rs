use super::*;

#[test]
fn durable_sidecar_replaced_while_waiting_serializes_snapshot_access() {
    use crate::test_support::wait::{WAIT_CAP, join_within, recv_within};
    use std::sync::mpsc;

    #[derive(Debug, PartialEq)]
    enum Event {
        Opened(u64, u64),
        Finished,
    }

    let opened = |file: &File| {
        let meta = file.metadata().unwrap();
        Event::Opened(meta.dev(), meta.ino())
    };
    let results = [false, true].map(|write| {
        let temp = tempfile::tempdir().unwrap();
        let store = Directory(Some(temp.path().join("records")));
        let name = key(&"replace-sidecar").unwrap();
        store.change(&name, |_| Ok(b"old".to_vec())).unwrap();
        let lock_path = store.path(&name, "lock").unwrap();
        let snapshot = store.path(&name, "json").unwrap();

        let old_lock = private_file(&lock_path, true, false).unwrap();
        old_lock.lock().unwrap();
        let (send, receive) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let notify_open = |file: &File| send.send(opened(file)).unwrap();
            let bytes = if write {
                store.change_after_open(
                    &name,
                    |previous| {
                        let mut bytes = previous.expect("initial snapshot");
                        bytes.extend(b"-updated");
                        Ok(bytes)
                    },
                    notify_open,
                )
            } else {
                store
                    .read_stable_after_open(&name, notify_open)
                    .map(|bytes| bytes.expect("initial snapshot"))
            };
            send.send(Event::Finished).unwrap();
            bytes.unwrap()
        });

        assert_eq!(recv_within(&receive, WAIT_CAP), opened(&old_lock));
        fs::remove_file(&lock_path).unwrap();
        let current_lock = private_file(&lock_path, true, true).unwrap();
        current_lock.lock().unwrap();
        assert_ne!(opened(&current_lock), opened(&old_lock));
        drop(old_lock);

        // Let a retry reach the replacement lock before publishing the current bytes.
        let _ = recv_within(&receive, WAIT_CAP);
        fs::write(snapshot, b"current").unwrap();
        drop(current_lock);
        join_within(waiter, WAIT_CAP)
    });

    for (bytes, (operation, expected)) in results.into_iter().zip([
        ("shared read", b"current".as_slice()),
        ("exclusive write", b"current-updated".as_slice()),
    ]) {
        assert_eq!(
            bytes, expected,
            "{operation} accessed the snapshot under the old inode"
        );
    }
}

#[test]
fn durable_publication_preserves_bytes_and_private_modes() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("private/records");
    let store = Directory(Some(root.clone()));
    let name = key(&"one").unwrap();
    assert_eq!(
        store.change(&name, |_| Ok(b"one".to_vec())).unwrap(),
        b"one"
    );
    assert_eq!(store.read(&name).unwrap().unwrap(), b"one");
    assert_eq!(
        fs::metadata(&root).unwrap().permissions().mode() & 0o777,
        0o700,
        "durable_directory_private_mode_contract"
    );
    assert_eq!(
        fs::metadata(store.path(&name, "json").unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "durable_snapshot_private_mode_contract"
    );
    assert!(!store.path(&name, "pending").unwrap().exists());
    assert_eq!(store.keys().unwrap(), [name]);
}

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
}

#[test]
fn durable_repair_requires_verified_snapshot_and_explicit_marker_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let store = Directory(Some(temp.path().join("records")));
    let name = key(&"repair").unwrap();
    store.change(&name, |_| Ok(b"old".to_vec())).unwrap();
    FAIL.with(|fail| fail.set(Some("after_rename")));
    assert!(store.change(&name, |_| Ok(b"new".to_vec())).is_err());
    FAIL.with(|fail| fail.set(None));
    let path = store.path(&name, "json").unwrap();
    let pending = store.path(&name, "pending").unwrap();
    let restarted = Directory(store.0.clone());
    let failure = restarted.read(&name).unwrap_err();
    assert!(
        failure.contains(&path.display().to_string())
            && failure.contains(&pending.display().to_string())
            && failure.contains("verifying")
            && failure.contains("restart"),
        "durable_recovery_action_names_actual_paths_contract: {failure}"
    );
    assert!(
        restarted
            .change(&name, |_| Ok(b"unverified".to_vec()))
            .is_err(),
        "durable_pending_marker_blocks_republication_contract"
    );
    // The fixture operator has verified/restored the intended bytes before clearing the marker.
    fs::write(&path, b"verified").unwrap();
    fs::remove_file(pending).unwrap();
    assert_eq!(restarted.read(&name).unwrap().unwrap(), b"verified");
}

#[test]
fn durable_store_root_symlink_is_refused_without_following_or_writing() {
    let temporary = tempfile::tempdir().unwrap();
    let actual = temporary.path().join("actual");
    fs::create_dir(&actual).unwrap();
    let logical = temporary.path().join("linked-store");
    std::os::unix::fs::symlink(&actual, &logical).unwrap();
    let directory = Directory(Some(logical.clone()));
    let name = key(&"must-not-follow").unwrap();
    assert!(
        directory.read(&name).is_err()
            && directory.keys().is_err()
            && directory
                .change(&name, |_| Ok(b"untrusted".to_vec()))
                .is_err(),
        "durable_store_root_symlink_is_not_authority_contract"
    );
    assert_eq!(
        fs::read_dir(&actual).unwrap().count(),
        0,
        "durable_root_symlink_never_writes_through_contract"
    );
    assert_eq!(fs::read_link(logical).unwrap(), actual);
}
