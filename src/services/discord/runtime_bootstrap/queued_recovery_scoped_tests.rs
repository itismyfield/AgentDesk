use super::*;
use crate::services::discord::runtime_bootstrap::test_fixture::queued_intervention as item;
use crate::services::discord::{make_shared_data_for_tests, runtime_store};
use crate::services::turn_orchestrator as queues;
use std::fs;
use std::path::Path;

fn fingerprint(path: &Path) -> Option<(Vec<u8>, std::time::SystemTime)> {
    fs::read(path)
        .ok()
        .zip(fs::metadata(path).ok()?.modified().ok())
}

#[tokio::test]
async fn s3act_b1_scoped_readers_preserve_foreign_files_and_mailboxes() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let shared = make_shared_data_for_tests();
    let (target, other) = (ChannelId::new(5340101), ChannelId::new(5340102));
    let (provider, token) = (&shared.provider, &shared.token_hash);
    queues::save_channel_queue(
        provider,
        token,
        target,
        &[item(11, "restored request")],
        Some(99),
    )
    .unwrap();
    queues::save_channel_pending_dispatch_marker(
        provider,
        token,
        target,
        &item(12, "restored request"),
        Some(99),
    )
    .unwrap();
    let tmp = runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(provider.as_str())
        .join(token)
        .join(format!(".{}.json.stale.tmp", other.get()));
    fs::write(&tmp, "foreign tmp").unwrap();
    // Windows timestamp updates require a writable file handle.
    fs::OpenOptions::new()
        .write(true)
        .open(&tmp)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
        .unwrap();
    let before = fingerprint(&tmp);
    let (queued, role) =
        queues::test_support::load_channel_pending_queue_checked(provider, token, target).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(role, Some(ChannelId::new(99)));
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(provider, token, target)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        fingerprint(&tmp),
        before,
        "scope must precede foreign cleanup"
    );
    assert!(
        shared.mailboxes.snapshot_all().await.is_empty(),
        "readers install nothing"
    );
}

#[test]
fn s3act_b1_checked_reads_distinguish_absence_from_corruption() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let (provider, target, token) = (ProviderKind::Claude, ChannelId::new(5340111), "scope");
    assert!(
        queues::test_support::load_channel_pending_queue_checked(&provider, token, target)
            .unwrap()
            .0
            .is_empty()
    );
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(
            &provider, token, target
        )
        .unwrap()
        .is_none()
    );
    let dir = runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(provider.as_str())
        .join(token);
    fs::create_dir_all(&dir).unwrap();
    for suffix in ["json", "dispatch"] {
        fs::write(dir.join(format!("{}.{}", target.get(), suffix)), "bad").unwrap();
    }
    assert!(
        queues::test_support::load_channel_pending_queue_checked(&provider, token, target).is_err()
    );
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(
            &provider, token, target
        )
        .is_err()
    );
}
