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
