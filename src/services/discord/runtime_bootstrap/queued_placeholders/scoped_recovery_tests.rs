use super::*;
use crate::services::discord::{inflight, make_shared_data_for_tests};
use crate::services::turn_orchestrator::{self as queues, InterventionMode};
use std::fs;
use std::path::Path;

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: serenity::UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "restored request".into(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

fn row(channel: u64) -> inflight::InflightTurnState {
    inflight::InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        11,
        12,
        "original request".into(),
        None,
        None,
        None,
        None,
        0,
    )
}

fn write_row(state: &inflight::InflightTurnState) -> std::path::PathBuf {
    let path = inflight::inflight_state_path(
        &inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        state.channel_id,
    );
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec_pretty(state).unwrap()).unwrap();
    path
}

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
    queues::save_channel_queue(provider, token, target, &[item(11)], Some(99)).unwrap();
    queues::save_channel_pending_dispatch_marker(provider, token, target, &item(12), Some(99))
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
    let placeholder = runtime_store::discord_queued_placeholders_root()
        .unwrap()
        .join(provider.as_str())
        .join(token)
        .join(format!("{}.json", other.get()));
    fs::create_dir_all(placeholder.parent().unwrap()).unwrap();
    fs::write(&placeholder, "malformed foreign placeholder").unwrap();
    let legacy = write_row(&row(other.get()));
    let mut json: serde_json::Value = serde_json::from_slice(&fs::read(&legacy).unwrap()).unwrap();
    json.as_object_mut().unwrap().remove("finalizer_turn_id");
    fs::write(&legacy, serde_json::to_vec(&json).unwrap()).unwrap();
    let before = [&tmp, &placeholder, &legacy].map(|path| fingerprint(path));
    let (queued, role) =
        queues::test_support::load_channel_pending_queue_checked(provider, token, target).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(role, Some(ChannelId::new(99)));
    assert!(
        queues::test_support::load_channel_pending_dispatch_marker_checked(provider, token, target)
            .unwrap()
            .is_some()
    );
    assert!(
        queued_placeholders_store::load_channel_queued_placeholders_checked(
            provider, token, target
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        [&tmp, &placeholder, &legacy].map(|path| fingerprint(path)),
        before,
        "scope must precede foreign cleanup and old-format backfill"
    );
    assert!(
        shared.mailboxes.snapshot_all().await.is_empty(),
        "readers install nothing"
    );
    assert!(shared.queued.queued_placeholders.is_empty());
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
    let path = runtime_store::discord_queued_placeholders_root()
        .unwrap()
        .join(provider.as_str())
        .join(token)
        .join(format!("{}.json", target.get()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for bytes in [
        "bad",
        "[{\"user_message_id\":0,\"placeholder_message_id\":5}]",
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(
            queued_placeholders_store::load_channel_queued_placeholders_checked(
                &provider, token, target
            )
            .is_err(),
            "malformed scoped placeholder must not read as empty"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            bytes,
            "failed read must not delete evidence"
        );
    }
}
