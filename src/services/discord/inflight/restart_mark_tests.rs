//! Restart marking from async shutdown code marks every row it can on a blocking worker, and
//! reports failed and unseen rows instead of stopping at the first.

use super::super::*;
use super::{
    RestartMarkReport, WriteFaultForTest, mark_restart_mode_blocking, short_pass_event_for_test,
    short_passes,
};

fn row(channel_id: u64) -> InflightTurnState {
    InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        Some("c2b-mark".to_string()),
        7,
        channel_id + 1,
        channel_id + 2,
        "hello".to_string(),
        None,
        None,
        None,
        None,
        0,
    )
}

/// A row whose marker write fails after its lock is held is a short pass while its sibling is
/// marked; the provider's next complete pass clears it.
#[tokio::test]
async fn c2b_failed_marker_write_keeps_a_short_pass_until_a_complete_pass() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let provider = ProviderKind::Codex;
    let root = inflight_runtime_root().unwrap();
    let (plain, faulted) = (6_325_972, 6_325_973);
    let path = |channel| inflight_state_path(&root, &provider, channel);
    for channel in [plain, faulted] {
        save_inflight_state_in_root(&root, &row(channel)).unwrap();
    }
    let codex_pass = || {
        short_passes()
            .into_iter()
            .map(|pass| serde_json::to_value(pass).unwrap())
            .find(|pass| pass["provider"] == "codex")
    };

    let fault = WriteFaultForTest::new(path(faulted));
    let report =
        mark_restart_mode_blocking(provider.clone(), InflightRestartMode::DrainRestart).await;

    assert_eq!(
        report,
        RestartMarkReport {
            marked: 1,
            failed: vec![faulted],
            skipped_receipt: Vec::new(),
            incomplete: false,
        }
    );
    assert_eq!(
        read_inflight_state_content(&path(plain)).and_then(|row| row.restart_mode),
        Some(InflightRestartMode::DrainRestart),
        "the sibling row left unmarked"
    );
    assert_eq!(
        codex_pass(),
        Some(serde_json::json!({
            "provider": "codex",
            "marked": 1,
            "failed": [faulted],
            "incomplete": false,
        }))
    );

    drop(fault);
    let report =
        mark_restart_mode_blocking(provider.clone(), InflightRestartMode::DrainRestart).await;

    assert_eq!(
        report,
        RestartMarkReport {
            marked: 2,
            failed: Vec::new(),
            skipped_receipt: Vec::new(),
            incomplete: false,
        }
    );
    assert_eq!(codex_pass(), None, "a complete pass keeps the short pass");
}

/// Rewrites a row the way a pre-finalizer-id build left it, so the scan must backfill it.
fn make_old_format(path: &std::path::Path) {
    let mut old: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("finalizer_turn_id");
    std::fs::write(path, serde_json::to_vec_pretty(&old).unwrap()).unwrap();
}

#[tokio::test]
async fn c2b_async_marking_marks_every_readable_row_and_reports_failed_and_unseen_rows() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        temp.path(),
    );
    let provider = ProviderKind::Codex;
    let root = inflight_runtime_root().unwrap();
    let (plain, old_a, old_b) = (6_325_940, 6_325_941, 6_325_942);
    let (failed_a, failed_b, unreadable) = (6_325_943, 6_325_944, 6_325_945);
    let path = |channel| inflight_state_path(&root, &provider, channel);
    for channel in [plain, old_a, old_b, failed_a, failed_b] {
        save_inflight_state_in_root(&root, &row(channel)).unwrap();
    }
    make_old_format(&path(old_a));
    make_old_format(&path(old_b));
    // A directory where the row lock file belongs makes that row's marker write fail.
    for channel in [failed_a, failed_b] {
        let lock = path(channel).with_extension("json.lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
    }
    std::fs::write(path(unreadable), [0xff, 0xfe, 0xfd]).unwrap();

    let mut report =
        mark_restart_mode_blocking(provider.clone(), InflightRestartMode::DrainRestart).await;
    report.failed.sort_unstable();

    assert_eq!(
        report,
        RestartMarkReport {
            marked: 3,
            failed: vec![failed_a, failed_b],
            skipped_receipt: Vec::new(),
            incomplete: true,
        }
    );
    for channel in [plain, old_a, old_b] {
        let marked = read_inflight_state_content(&path(channel)).expect("marked row");
        assert_eq!(
            marked.restart_mode,
            Some(InflightRestartMode::DrainRestart),
            "channel {channel} left unmarked"
        );
    }
    let event = short_pass_event_for_test().expect("short pass reported as an error event");
    let mut event_failed: Vec<u64> = serde_json::from_value(event["failed"].clone()).unwrap();
    event_failed.sort_unstable();
    assert_eq!(event_failed, vec![failed_a, failed_b]);
    assert_eq!(event["incomplete"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn marking_waits_on_a_row_lock_off_the_scheduler_thread() {
    use super::super::store::boot_observation::Probe;
    use crate::test_support::wait::{await_within, join_within, poll_within, recv_within};
    use std::time::Duration;

    let temp = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(temp.path());
    let provider = ProviderKind::Codex;
    let root = inflight_runtime_root().unwrap();
    let channel = 6_325_990;
    save_inflight_state_in_root(&root, &row(channel)).unwrap();
    let path = inflight_state_path(&root, &provider, channel);
    let guard = lock_inflight_state_path(&path).unwrap();
    let (_boot_release, boot_latch) = tokio::sync::oneshot::channel();
    let probe = Probe::new(root, boot_latch);

    let cap = Duration::from_secs(5);
    let (release, release_request) = std::sync::mpsc::channel();
    // The watchdog releases the sidecar even if marking blocks the only scheduler thread.
    let releaser = std::thread::spawn(move || {
        let _guard = guard;
        recv_within(&release_request, cap);
    });

    let marking = mark_restart_mode_blocking(provider, InflightRestartMode::DrainRestart);
    tokio::pin!(marking);
    assert!(futures::poll!(marking.as_mut()).is_pending());
    poll_within(
        async || match probe.counts().sources.get(&path) {
            Some([locks, _, _]) if *locks > 0 => Ok(()),
            _ => Err("marking has not reached the held sidecar".into()),
        },
        cap,
        "restart marking sidecar contention",
    )
    .await
    .unwrap();
    release.send(()).unwrap();
    join_within(releaser, cap);
    assert_eq!(await_within(marking, cap).await.marked, 1);
}

#[cfg(unix)]
#[test]
fn agy_print_restart_reaps_only_the_previous_local_generation() {
    use std::fs;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::services::agent_protocol::StreamMessage;
    use crate::services::platform::BinaryResolution;
    use crate::services::provider::CancelToken;
    use crate::services::stream_json_cli::{
        child_ownership,
        codec::AgyCodec,
        runner::{PreparedCommand, run_prepared},
    };

    const CASE: &str = "I8621_SUBPROCESS";
    const FIXTURE: &str = r#"#!/bin/sh
case "$AGY_FIXTURE" in
    */retry)
        printf 'started\n' > "$AGY_FIXTURE"
        printf '%s\n' '{"event":"result","status":"SUCCESS","response":"agy retry response"}'
        exit 0
        ;;
esac
sleep 180 &
printf '%s %s\n' "$$" "$!" > "$AGY_FIXTURE.tmp"
mv "$AGY_FIXTURE.tmp" "$AGY_FIXTURE"
printf '%s\n' '{"event":"result","status":"SUCCESS","response":"partial agy response"}'
wait
"#;

    fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(Instant::now() < deadline, "fixture deadline expired");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn pids(root: &Path, name: &str) -> [u32; 2] {
        let text = until(|| fs::read_to_string(root.join(name)).ok());
        let mut fields = text.split_whitespace().map(|field| field.parse().unwrap());
        [fields.next().unwrap(), fields.next().unwrap()]
    }

    fn alive(pid: u32) -> bool {
        let status = Command::new("/bin/ps")
            .args(["-p", &pid.to_string(), "-o", "stat="])
            .output()
            .unwrap();
        status.status.success()
            && !String::from_utf8_lossy(&status.stdout)
                .trim_start()
                .starts_with('Z')
    }

    fn launch(
        root: &Path,
        name: &str,
        token: Arc<CancelToken>,
    ) -> (
        std::sync::mpsc::Receiver<StreamMessage>,
        std::thread::JoinHandle<Result<(), String>>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let executable = root.join("agy");
        let command = PreparedCommand {
            executable: executable.clone(),
            resolution: BinaryResolution {
                requested_binary: "agy".into(),
                resolved_path: Some(executable.to_string_lossy().into_owned()),
                canonical_path: None,
                attempts: vec![],
                source: None,
                failure_kind: None,
                exec_path: None,
            },
            args: vec!["--print".into(), "test".into()],
            redacted_args: vec!["--print".into()],
            current_dir: root.to_path_buf(),
            env: vec![(
                "AGY_FIXTURE".into(),
                root.join(name).to_string_lossy().into_owned(),
            )],
            unset_env: vec![],
            codec: Box::new(AgyCodec::new()),
        };
        let task = std::thread::spawn(move || {
            run_prepared(command, tx, Duration::from_secs(30), Some(token))
        });
        (rx, task)
    }

    if let Ok(case) = std::env::var(CASE) {
        let root = crate::config::runtime_root().unwrap();
        let singleton =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
        child_ownership::initialize(Some(&root), Some(&singleton));
        if case == "retry" {
            let records = root.join("runtime/agy-print");
            let saved = records.with_extension("saved");
            fs::rename(&records, &saved).unwrap();
            fs::write(&records, "").unwrap();
            let (_rx, first) = launch(&root, "failed", Arc::new(CancelToken::new()));
            let error = first.join().unwrap().unwrap_err();
            assert!(!error.contains("ownership is held"), "{error}");
            assert!(!root.join("failed").exists());
            fs::remove_file(&records).unwrap();
            fs::rename(&saved, &records).unwrap();
            let (_rx, second) = launch(&root, "retry", Arc::new(CancelToken::new()));
            second.join().unwrap().unwrap();
            assert!(root.join("retry").is_file());
            return;
        }
        if case == "crash" {
            let _old = launch(&root, "old", Arc::new(CancelToken::new()));
            let _foreign = launch(&root, "foreign", Arc::new(CancelToken::new()));
            std::thread::park();
            unreachable!("the parent kills only this runtime");
        }

        // Represents the first input accepted by the new generation.
        assert!(pids(&root, "old").into_iter().all(|pid| !alive(pid)));
        for name in ["foreign", "legacy"] {
            assert!(pids(&root, name).into_iter().all(alive), "{name}");
        }
        let token = Arc::new(CancelToken::new());
        let _rx = launch(&root, "current", token.clone());
        let current = pids(&root, "current");
        assert!(!child_ownership::rescan_for_test().unwrap());
        assert!(current.into_iter().all(alive));
        token.publish_cancel("fixture_cleanup");
        until(|| current.into_iter().all(|pid| !alive(pid)).then_some(()));
        until(|| {
            (fs::read_dir(root.join("runtime/agy-print"))
                .unwrap()
                .count()
                == 1)
                .then_some(())
        });
        return;
    }

    struct FixtureChild(Child);
    impl Drop for FixtureChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Cleanup(Vec<(u32, crate::services::process::ProcessIdentity)>);
    impl Cleanup {
        fn track(&mut self, pid: u32) {
            self.0
                .push((pid, crate::services::process::ProcessIdentity::capture(pid)));
        }
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for (pid, identity) in self.0.drain(..) {
                crate::services::process::kill_pid_tree_if_identity_matches(pid, identity);
            }
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("runtime")).unwrap();
    fs::create_dir(root.join("home")).unwrap();
    fs::write(root.join("agy"), FIXTURE).unwrap();
    fs::set_permissions(root.join("agy"), fs::Permissions::from_mode(0o700)).unwrap();
    let test = concat!(
        module_path!(),
        "::agy_print_restart_reaps_only_the_previous_local_generation"
    );
    let test = test
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(test);
    let spawn = |case: &str| {
        FixtureChild(
            Command::new(std::env::current_exe().unwrap())
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", root.join("home"))
                .env("AGENTDESK_ROOT_DIR", &root)
                .env(CASE, case)
                .args(["--exact", test, "--nocapture", "--test-threads=1"])
                .stdin(Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let _legacy = FixtureChild(
        Command::new(root.join("agy"))
            .arg("--print")
            .arg("unmarked")
            .env("AGY_FIXTURE", root.join("legacy"))
            .process_group(0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut cleanup = Cleanup(Vec::new());
    cleanup.track(pids(&root, "legacy")[0]);

    let retry_exit = spawn("retry").0.wait().unwrap();
    let mut old_runtime = spawn("crash");
    let old = pids(&root, "old");
    let foreign = pids(&root, "foreign");
    let old_group = unsafe { libc::getpgid(old[0] as i32) };
    let foreign_group = unsafe { libc::getpgid(foreign[0] as i32) };
    assert!(old_group > 1 && foreign_group > 1 && old_group != foreign_group);
    cleanup.track(old_group as u32);
    cleanup.track(foreign_group as u32);
    old_runtime.0.kill().unwrap();
    assert!(!old_runtime.0.wait().unwrap().success());
    // A runtime death alone leaves the provider and its tool alive.
    assert!(old.into_iter().all(alive));

    let records = root.join("runtime/agy-print");
    let mut foreign_record = None;
    for entry in fs::read_dir(&records).unwrap() {
        let path = entry.unwrap().path().join("owner.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if record["pgid"].as_i64() == Some(i64::from(foreign_group)) {
            record["owner"]["node"] = serde_json::json!("i8621-foreign-node");
            record["owner"]["machine"] = serde_json::json!("i8621-foreign-machine");
            record["owner"]["boot"] = serde_json::json!("f088dbe9-d04b-4556-bc9b-e40d04a3f4cb");
            foreign_record = Some(path.clone());
        } else {
            assert_eq!(record["pgid"].as_i64(), Some(i64::from(old_group)));
            record["owner"]["node"] = serde_json::json!("i8621-previous-hostname");
        }
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    }
    let foreign_record = foreign_record.expect("foreign ownership record");

    let mut next = spawn("boot");
    let exit = until(|| next.0.try_wait().unwrap());
    assert!(
        retry_exit.success() && exit.success(),
        "retry={retry_exit}, boot={exit}"
    );
    assert!(foreign_record.is_file());
    assert!(foreign.into_iter().all(alive));
    assert!(pids(&root, "legacy").into_iter().all(alive));
    assert_eq!(fs::read_dir(&records).unwrap().count(), 1);
}
