use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use adk_test_support::test_support::wait::{WAIT_CAP, await_within, poll_within};
use serde_json::Value;

use super::{CommandResult, run};

const FENCE_FIXTURE: &str = "AGENTDESK_ROUTINE_RUNNER_FENCE_FIXTURE";

struct KillGroups(Vec<i32>);

impl Drop for KillGroups {
    fn drop(&mut self) {
        for pgid in &self.0 {
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

fn alive(pid: i32) -> bool {
    let output = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    output.status.success()
        && !String::from_utf8_lossy(&output.stdout)
            .trim_start()
            .starts_with('Z')
}

fn pids(dir: &Path) -> Vec<i32> {
    std::fs::read_to_string(dir.join("pids"))
        .unwrap_or_default()
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect()
}

async fn all_gone(pids: &[i32]) {
    poll_within(
        async || match pids.iter().find(|pid| alive(**pid)) {
            Some(pid) => Err(format!("pid {pid} is still alive")),
            None => Ok(()),
        },
        WAIT_CAP,
        "runner processes exit",
    )
    .await
    .unwrap();
}

async fn pids_written(dir: &Path, count: usize) -> Vec<i32> {
    poll_within(
        async || {
            let pids = pids(dir);
            (pids.len() >= count)
                .then_some(pids)
                .ok_or_else(|| "pids not written".to_owned())
        },
        WAIT_CAP,
        "runner writes its pids",
    )
    .await
    .unwrap()
}

async fn sh(dir: &Path, script: &str, timeout: Duration) -> CommandResult {
    let (result, _admission) = run(
        "/bin/sh".into(),
        vec!["-c".into(), script.into()],
        dir.to_string_lossy().into_owned(),
        timeout,
    )
    .await;
    result
}

#[tokio::test]
async fn timeout_stops_every_group_member_and_spares_a_foreign_group() {
    use std::os::unix::process::CommandExt;
    let dir = tempfile::tempdir().unwrap();
    let mut foreign = Command::new("/bin/sleep")
        .arg("600")
        .process_group(0)
        .spawn()
        .unwrap();
    let foreign_pid = foreign.id() as i32;
    let mut cleanup = KillGroups(vec![foreign_pid]);

    let result = sh(
        dir.path(),
        "sleep 600 & echo $! > pids; sleep 600 & echo $! >> pids; wait",
        Duration::from_secs(2),
    )
    .await;
    let members = pids(dir.path());
    cleanup.0.extend(&members);

    assert_eq!(result.status, "failed", "{:?}", result.result_json);
    assert_eq!(result.result_json["timed_out"], true);
    assert_eq!(result.result_json["capture_incomplete"], false);
    assert_eq!(members.len(), 2);
    all_gone(&members).await;
    assert!(alive(foreign_pid), "a foreign group must survive");
    drop(cleanup);
    foreign.wait().unwrap();
}

#[tokio::test]
async fn normal_exit_settles_within_the_drain_window_and_stops_leftover_children() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let result = sh(
        dir.path(),
        "echo hi; sleep 600 & echo $! > pids",
        Duration::from_secs(60),
    )
    .await;
    let elapsed = started.elapsed();
    let leftover = pids(dir.path());
    let _cleanup = KillGroups(leftover.clone());

    assert_eq!(result.status, "succeeded", "{:?}", result.result_json);
    assert_eq!(result.result_json["exit_code"], 0);
    assert_eq!(result.result_json["stdout"], "hi\n");
    assert_eq!(result.result_json["capture_incomplete"], false);
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    all_gone(&leftover).await;
}

#[tokio::test]
async fn escaped_descendant_holding_the_pipe_ends_capture_after_the_drain_window() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let result = sh(
        dir.path(),
        "python3 -c 'import os, time; os.setsid(); open(\"pids\", \"w\").write(str(os.getpid())); time.sleep(3)\nwhile True: print(\"late\", flush=True); time.sleep(0.1)' & \
         while [ ! -s pids ]; do sleep 0.05; done; echo leader-done",
        Duration::from_secs(60),
    )
    .await;
    let elapsed = started.elapsed();
    let escaped = pids(dir.path());
    let _cleanup = KillGroups(escaped.clone());

    assert_eq!(result.status, "succeeded", "{:?}", result.result_json);
    assert_eq!(result.result_json["capture_incomplete"], true);
    assert_eq!(result.result_json["stdout"], "leader-done\n");
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    all_gone(&escaped).await;
}

#[tokio::test]
async fn large_stdout_and_stderr_are_captured_concurrently_with_exact_dropped_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let result = sh(
        dir.path(),
        "head -c 102400 /dev/zero >&2; head -c 204800 /dev/zero",
        Duration::from_secs(20),
    )
    .await;
    let json = &result.result_json;

    assert_eq!(result.status, "succeeded", "{json:?}");
    assert_eq!(json["timed_out"], false);
    assert_eq!(json["stdout_bytes"], 204800);
    assert_eq!(json["stdout_dropped_bytes"], 204800 - 65536);
    assert_eq!(json["stderr_bytes"], 102400);
    assert_eq!(json["stderr_dropped_bytes"], 102400 - 65536);
    assert_eq!(json["stdout"].as_str().unwrap().len(), 65536);
}

#[tokio::test]
async fn exit_code_signal_and_spawn_error_are_terminal_failures() {
    let dir = tempfile::tempdir().unwrap();
    let exited = sh(dir.path(), "exit 2", Duration::from_secs(20)).await;
    assert_eq!(exited.status, "failed");
    assert_eq!(exited.result_json["exit_code"], 2);

    let signalled = sh(dir.path(), "kill -KILL $$", Duration::from_secs(20)).await;
    assert_eq!(signalled.status, "failed");
    assert_eq!(signalled.result_json["status"], "signal");
    assert_eq!(signalled.result_json["signal"], libc::SIGKILL);

    let (missing, admission) = run(
        "/no/such/program".into(),
        Vec::new(),
        dir.path().to_string_lossy().into_owned(),
        Duration::from_secs(20),
    )
    .await;
    assert!(admission.is_none());
    assert_eq!(missing.status, "failed");
    assert_eq!(missing.result_json["status"], "spawn_error");
}

#[tokio::test]
async fn dropping_the_runner_future_stops_its_group() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    let handle = tokio::spawn(run(
        "/bin/sh".into(),
        vec![
            "-c".into(),
            "echo $$ > pids; sleep 600 & echo $! >> pids; wait".into(),
        ],
        path,
        Duration::from_secs(600),
    ));
    let members = pids_written(dir.path(), 2).await;
    let _cleanup = KillGroups(vec![members[0]]);

    handle.abort();
    let _ = handle.await;
    all_gone(&members).await;
}

async fn in_fence_process(test: &str) {
    let module = module_path!();
    let module = module
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module);
    let status = await_within(
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
            .env(FENCE_FIXTURE, "1")
            .kill_on_drop(true)
            .status(),
        WAIT_CAP,
    )
    .await
    .unwrap();
    assert!(status.success(), "{test} fixture failed: {status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_and_restart_drain_stop_each_group_once_after_its_result_is_stored() {
    if std::env::var_os(FENCE_FIXTURE).is_some() {
        fence_fixture().await;
        return;
    }
    in_fence_process("shutdown_and_restart_drain_stop_each_group_once_after_its_result_is_stored")
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_drain_fails_while_a_stopped_group_result_is_unstored() {
    if std::env::var_os(FENCE_FIXTURE).is_some() {
        unstored_fixture().await;
        return;
    }
    in_fence_process("restart_drain_fails_while_a_stopped_group_result_is_unstored").await;
}

async fn unstored_fixture() {
    use crate::services::stream_json_cli::child_ownership::drain_for_restart;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    let owner = tokio::spawn(async move {
        let (result, admission) = run(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "echo $$ > pids; sleep 600 & echo $! >> pids; wait".into(),
            ],
            path,
            Duration::from_secs(600),
        )
        .await;
        drop(admission);
        result
    });
    let members = pids_written(dir.path(), 2).await;
    let _cleanup = KillGroups(vec![members[0]]);

    let drained = await_within(drain_for_restart(), WAIT_CAP).await;
    assert!(
        drained.is_err(),
        "a result that was never stored must not settle the drain"
    );
    all_gone(&members).await;
    let result = await_within(owner, WAIT_CAP).await.unwrap();
    assert_eq!(result.status, "interrupted", "{:?}", result.result_json);
}

async fn fence_fixture() {
    use crate::services::stream_json_cli::child_ownership::{drain_for_restart, shutdown};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_string_lossy().into_owned();
    let stored = Arc::new(AtomicBool::new(false));
    let marker = stored.clone();
    let (ready, prepared) = tokio::sync::oneshot::channel();
    let (permit, allowed) = tokio::sync::oneshot::channel();
    let owner = async move {
        let (result, admission) = run(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                "trap 'echo term >> terms' TERM; echo $$ > pids; sleep 600 & echo $! >> pids; wait"
                    .into(),
            ],
            path,
            Duration::from_secs(600),
        )
        .await;
        let mut admission = admission.expect("running command holds admission");
        ready.send(()).expect("shutdown controller");
        await_within(allowed, WAIT_CAP)
            .await
            .expect("storage permit");
        marker.store(true, Ordering::Release);
        admission.settle();
        drop(admission);
        result
    };
    let controller = async {
        let members = pids_written(dir.path(), 2).await;
        let _cleanup = KillGroups(vec![members[0]]);
        let stopping = shutdown();
        tokio::pin!(stopping);
        await_within(
            async {
                tokio::select! {
                    biased;
                    outcome = &mut stopping => panic!("shutdown before storage: {outcome:?}"),
                    signal = prepared => signal.expect("command result ready"),
                }
            },
            WAIT_CAP,
        )
        .await;
        assert!(!stored.load(Ordering::Acquire));
        permit.send(()).expect("owner waiting for storage");
        await_within(stopping, WAIT_CAP).await.unwrap();
        assert!(
            stored.load(Ordering::Acquire),
            "shutdown must wait for storage"
        );
        all_gone(&members).await;
    };
    let (result, ()) = tokio::join!(owner, controller);
    await_within(shutdown(), WAIT_CAP).await.unwrap();
    let _first = await_within(drain_for_restart(), WAIT_CAP).await.unwrap();
    let _second = await_within(drain_for_restart(), WAIT_CAP).await.unwrap();

    assert_eq!(result.status, "interrupted", "{:?}", result.result_json);
    let terms = std::fs::read_to_string(dir.path().join("terms")).unwrap_or_default();
    assert_eq!(terms.lines().count(), 1, "group stopped once: {terms:?}");

    let (late, admission) = run(
        "/bin/sh".into(),
        vec!["-c".into(), "echo late > late".into()],
        dir.path().to_string_lossy().into_owned(),
        Duration::from_secs(20),
    )
    .await;
    assert!(admission.is_none());
    assert_eq!(late.result_json["status"], Value::from("spawn_error"));
    assert!(
        !dir.path().join("late").exists(),
        "a closed fence admits nothing"
    );
}
