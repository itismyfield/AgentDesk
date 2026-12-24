#[cfg(unix)]
#[test]
fn env_runtime_fixtures_finish_in_parallel() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // The PG classifier reads each exact child ID from a single-line literal.
    let fixtures = [
        "launch::ke_turn_tests::turn_lifecycle_queue_truth::policy_observability::cancel_without_a_runtime_is_kept_and_records_no_cancel",
        "services::discord::dl_turn_bridge_unix_test_host::judged_stop_tests::stop_empty_and_unreachable_mailboxes_never_borrow_named_authority",
    ];
    let expected_summary = format!("{} passed; 0 failed; 0 ignored", fixtures.len());
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for round in 0..3 {
        let output = tempfile::tempfile().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(fixtures)
            .args(["--exact", "--test-threads=8"])
            .stdout(Stdio::from(output.try_clone().unwrap()))
            .stderr(Stdio::from(output.try_clone().unwrap()))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        use std::io::{Read, Seek, SeekFrom};
        let mut output = output;
        output.seek(SeekFrom::Start(0)).unwrap();
        let mut log = String::new();
        output.read_to_string(&mut log).unwrap();
        println!("parallel fixture round {round}:\n{log}");
        assert!(
            status.is_some_and(|status| status.success()),
            "round {round}: fixtures failed or deadlocked\n{log}"
        );
        assert!(
            log.contains(&expected_summary),
            "round {round}: incomplete fixture coverage\n{log}"
        );
    }
}
