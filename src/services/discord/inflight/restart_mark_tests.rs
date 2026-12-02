//! Restart marking from async shutdown code marks every row it can on a blocking worker, and
//! reports failed and unseen rows instead of stopping at the first.

use super::super::*;
use super::{RestartMarkReport, WriteFaultForTest, mark_restart_mode_blocking, short_passes};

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
