use super::*;
use crate::config::TestRuntimeRootGuard;
use serde_json::{Value, json};

const TOKEN: &str = "discord_c2adc5461e12b989";

fn context() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN, None)
}

fn write_v2(root: &Path, channel: ChannelId, items: Value) -> (std::path::PathBuf, String) {
    let path = pending_queue_file_path(&ProviderKind::Claude, TOKEN, channel).unwrap();
    assert!(path.starts_with(root));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = serde_json::to_string_pretty(&json!({
        "version": 2,
        "items": items,
        "head_injection": null,
        "retained_inputs": [],
        "terminal_identities": [],
        "namespace": format!("claude/{TOKEN}"),
        "admission_receipts": (0..17).map(|id| format!("tk:camping:{id}")).collect::<Vec<_>>(),
        "admission_sequence": 17
    }))
    .unwrap();
    std::fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

#[test]
fn restart_drain_all_leaves_unowned_v2_items_uncounted_and_unchanged() {
    let root = TestRuntimeRootGuard::new();
    run_async(async {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(7_884_002);
        let (path, bytes) = write_v2(
            root.path(),
            channel,
            json!([{
                "author_id": 7, "message_id": 78842, "channel_id": channel.get(),
                "text": "V2 owner input", "queued_generation": 17
            }]),
        );
        registry
            .handle(channel)
            .clear_recovery_marker_or_refused()
            .await
            .unwrap();
        let drain = registry
            .restart_drain_all(&ProviderKind::Claude, TOKEN, &dashmap::DashMap::new())
            .await;
        assert_eq!(drain.queued_count, 0);
        assert!(drain.persistence_errors.is_empty(), "{drain:?}");
        assert_eq!(std::fs::read_to_string(path).unwrap(), bytes);
    });
}

#[test]
fn restart_drain_all_still_persists_and_counts_legacy_items() {
    let root = TestRuntimeRootGuard::new();
    run_async(async {
        let registry = ChannelMailboxRegistry::default();
        let channel = ChannelId::new(7_884_005);
        assert!(
            registry
                .handle(channel)
                .enqueue(
                    single_source_intervention(MessageId::new(78_845), "legacy input"),
                    context(),
                )
                .await
                .enqueued
        );
        let path = pending_queue_file_path(&ProviderKind::Claude, TOKEN, channel).unwrap();
        assert!(path.starts_with(root.path()));
        std::fs::remove_file(&path).unwrap();
        let drain = registry
            .restart_drain_all(&ProviderKind::Claude, TOKEN, &dashmap::DashMap::new())
            .await;
        assert_eq!(drain.queued_count, 1);
        assert!(drain.persistence_errors.is_empty(), "{drain:?}");
        let saved: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved[0]["message_id"], 78_845);
    });
}
