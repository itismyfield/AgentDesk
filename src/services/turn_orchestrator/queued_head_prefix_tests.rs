//! The actor's choice of the first ready input: parked inputs ahead of it move behind it in the
//! reserving write, and a stale, unreadable or untypable choice reserves nothing.

use super::*;

fn retry_record(channel: ChannelId, id: u64) -> PathBuf {
    let queues = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let retries = queues
        .parent()
        .unwrap()
        .join("discord_busy_followup_retries");
    retries.join(format!("claude/{}/{id}.json", channel.get()))
}

fn write_record(channel: ChannelId, id: u64, content: &str) {
    let record = retry_record(channel, id);
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(record, content).unwrap();
}

/// Spends the input's retry budget, as the store's own latch records it.
fn park(channel: ChannelId, id: u64) {
    let budget = serde_json::json!({ "notice_message_id": 9, "busy_retry_count": 3,
        "first_busy_retry_at_ms": 1, "active_retry_ms": 0, "capped": true, "notice_bound": true });
    write_record(channel, id, &budget.to_string());
}

async fn seed(channel: ChannelId, items: &[Intervention]) -> ChannelMailboxHandle {
    let handle = ChannelMailboxRegistry::default().handle(channel);
    for item in items {
        let mut item = item.clone();
        item.merge_consecutive = false;
        assert!(handle.enqueue(item, ctx()).await.enqueued);
    }
    handle
}

async fn ids(handle: &ChannelMailboxHandle) -> Vec<u64> {
    let queue = handle.snapshot().await.intervention_queue;
    queue.iter().map(|item| item.message_id.get()).collect()
}

fn disk_ids(channel: ChannelId) -> Vec<u64> {
    let disk = disk(channel);
    let items = if disk.is_array() {
        &disk
    } else {
        &disk["items"]
    };
    let id = |item: &serde_json::Value| item["message_id"].as_u64().unwrap();
    items.as_array().unwrap().iter().map(id).collect()
}

async fn claim(handle: &ChannelMailboxHandle, expected: &Intervention) -> &'static str {
    label(
        &handle
            .claim_queued_head(QueueIdentity::of(expected), ctx())
            .await,
    )
}

/// The first ready input decides alone. One that cannot be typed is not overtaken by a plain one
/// behind it, and an unreadable input holds back what follows it but not what precedes it.
#[test]
fn nothing_behind_an_untypable_or_unreadable_input_overtakes_it() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_813_603);
        let items = [
            human(81, 7, "parked"),
            human(82, 7, "!command"),
            human(83, 7, "plain tail"),
        ];
        let handle = seed(channel, &items).await;
        park(channel, 81);
        assert_eq!(claim(&handle, &items[1]).await, "not_eligible");
        assert_eq!(claim(&handle, &items[2]).await, "contended");
        assert!(disk(channel).is_array());
        assert_eq!(ids(&handle).await, [81, 82, 83]);

        let behind = ChannelId::new(6_813_604);
        let pair = [human(84, 7, "head"), human(85, 7, "unreadable tail")];
        let handle = seed(behind, &pair).await;
        write_record(behind, 85, "{");
        let _held = reserve(&handle, &pair[0]).await;

        let ahead = ChannelId::new(6_813_605);
        let pair = [human(86, 7, "unreadable head"), human(87, 7, "tail")];
        let handle = seed(ahead, &pair).await;
        write_record(ahead, 86, "{");
        assert_eq!(claim(&handle, &pair[1]).await, "not_eligible");
        assert!(disk(ahead).is_array());
    });
}
