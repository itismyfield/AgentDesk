use super::*;

#[test]
fn hosted_admission_stop_file_latches_until_restart_and_any_env_value_but_on_stops() {
    let root = tempfile::tempdir().unwrap();
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _restore =
        crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("ADK_HOSTED_ADMISSION");
    let stop = root.path().join("hosted/admission-off");
    let admission = Admission::from_env(stop_file_path);
    assert_eq!(admission.check(), Ok(()), "no env value and no stop file");
    std::fs::create_dir_all(stop.parent().unwrap()).unwrap();
    std::fs::write(&stop, b"").unwrap();
    assert_eq!(admission.check(), Err(StopCause::File));
    std::fs::remove_file(&stop).unwrap();
    assert_eq!(
        admission.check(),
        Err(StopCause::File),
        "removing the file does not reopen admission"
    );
    assert_eq!(
        Admission::from_env(stop_file_path).check(),
        Ok(()),
        "a restart after removing the file reopens admission"
    );
    assert_eq!(
        Admission::new(true, None).check(),
        Err(StopCause::ProbeError),
        "no runtime root"
    );

    let open = root.path().join("absent");
    assert_eq!(Admission::from_env(|| Some(open.clone())).check(), Ok(()));
    for (value, expected) in [
        ("off", false),
        ("OFF", false),
        ("0", false),
        (" NO ", false),
        ("FaLsE", false),
        ("on", true),
        (" TrUe ", true),
        ("yes", true),
        ("1", true),
        ("of", true),
        ("", true),
        (" on", true),
    ] {
        unsafe { std::env::set_var("ADK_HOSTED_ADMISSION", value) };
        let expected = if expected {
            Ok(())
        } else {
            Err(StopCause::Env)
        };
        assert_eq!(
            Admission::from_env(|| Some(open.clone())).check(),
            expected,
            "{value:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn hosted_admission_failed_stop_file_check_stops_only_that_call() {
    let root = tempfile::tempdir().unwrap();
    let blocked = root.path().join("blocked");
    std::fs::write(&blocked, b"").unwrap();
    let unreadable = Admission::new(true, Some(blocked.join("admission-off")));
    assert_eq!(unreadable.check(), Err(StopCause::ProbeError));
    std::fs::remove_file(&blocked).unwrap();
    assert_eq!(unreadable.check(), Ok(()), "a failed check does not latch");
}
