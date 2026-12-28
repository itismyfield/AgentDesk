use super::*;
use std::fs;

#[test]
fn critical_atomic_write_returns_error_for_unwritable_parent_path() {
    let tmp = tempfile::tempdir().unwrap();
    let parent_file = tmp.path().join("not-a-dir");
    fs::write(&parent_file, "blocking-file").unwrap();
    let target = parent_file.join("queue.json");

    critical_publish(
        &target,
        "[]",
        AtomicWriteContext::new("discord_pending_queue")
            .provider("codex")
            .token_hash("discord_deadbeef")
            .channel_id(42),
    )
    .expect_err("critical write must expose persistence failure");
}

#[test]
fn atomic_write_stage_failures_preserve_bytes_and_observations() {
    use crate::domain::atomic_write::{Stage, tests::FaultGuard};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("discord_last_message/codex/42.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old = r#"{"user_msg_id":7}"#;
    fs::write(&path, old).unwrap();
    for stage in [
        Stage::CreateDir,
        Stage::CreateTemp,
        Stage::Write,
        Stage::FileSync,
        Stage::Rename,
    ] {
        for errno in [5, 28] {
            let _fault = FaultGuard::new(&path, stage, errno);
            atomic_write(&path, r#"{"user_msg_id":8}"#)
                .expect_err("a failed syscall must never report success");
            assert_eq!(fs::read_to_string(&path).unwrap(), old);
            if errno == 28 {
                assert!(
                    crate::services::disk_monitor::enospc_recent(),
                    "ENOSPC must reach the disk monitor"
                );
            }
        }
    }
    atomic_write(&path, r#"{"user_msg_id":8}"#).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"user_msg_id":8}"#);
}

#[test]
fn atomic_write_real_rename_failure_preserves_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("discord_last_message/codex/42.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"user_msg_id":7}"#).unwrap();
    let fault = rename_fault::Armed::new(&path);
    atomic_write(&path, "new").unwrap_err();
    assert_eq!(fault.evidence().0, 1);
    assert_eq!(fault.evidence().1.len(), 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"user_msg_id":7}"#);
}
