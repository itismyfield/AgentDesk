use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::pending_queue_persistence::{
    PendingQueueItem, pending_queue_file_path,
};
use crate::services::turn_orchestrator::queued_head::v2::{Owner, source_admission::Custody};
use crate::services::turn_orchestrator::test_support::{AGENTDESK_ROOT_DIR_ENV, lock_test_env};
use poise::serenity_prelude::ChannelId;
use std::sync::MutexGuard;

const CHANNEL: u64 = 7_240_201;
const SOURCE: &str = r#"{"message_id":17,"queued_generation":71,"enqueued_at_epoch_us":1700000000000000,"preserve_on_cancel":true}"#;
// The pre-origin serializer's complete field order and omission rules, without a schema upgrade.
const ITEM: &str = r#"{"author_id":3,"author_is_bot":false,"message_id":17,"created_at_wall_time_ms":1700000000000,"queued_generation":71,"source_message_ids":[17],"source_message_queued_generations":[{"message_id":17,"queued_generation":71,"enqueued_at_epoch_us":1700000000000000,"preserve_on_cancel":true}],"text":"first body","reply_context":null,"has_reply_boundary":false,"merge_consecutive":true,"channel_id":7240201,"channel_name":null,"override_channel_id":null}"#;

struct Root {
    _dir: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl Root {
    fn new() -> Self {
        let lock = lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, dir.path()) };
        Self {
            _dir: dir,
            _lock: lock,
        }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
    }
}

#[test]
fn v2_queue_file_without_origin_loads_and_resaves_without_new_fields() {
    let _root = Root::new();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(CHANNEL);
    let path = pending_queue_file_path(&provider, "origin-old", channel).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let namespace = "claude/origin-old";
    let raw = format!(
        r#"{{"version":2,"namespace":"{namespace}","items":[{ITEM}],"head_injection":null,"retained_inputs":[],"terminal_identities":[]}}"#
    );
    std::fs::write(&path, raw).unwrap();
    let mut owner = Owner::adopt(path.clone(), namespace.into()).unwrap();
    let queue = &owner.snapshot.items;
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].source_message_queued_generations[0].origin, None);
    assert_eq!(
        queue[0].source_message_queued_generations[0].origin_id,
        None
    );
    let next: PendingQueueItem = serde_json::from_value(serde_json::json!({"author_id":3,"message_id":18,"queued_generation":72,"source_message_ids":[18],"text":"another input","channel_id":CHANNEL})).unwrap();
    assert!(matches!(
        Custody::new(&next).advance(&mut owner).unwrap(),
        crate::services::turn_orchestrator::queued_head::v2::source_admission::Admitted::Queued
    ));
    drop(owner);
    let saved = Owner::adopt(path, namespace.into()).unwrap();
    assert_eq!(saved.snapshot.items.len(), 2);
    assert_eq!(
        serde_json::to_string(&saved.snapshot.items[0].source_message_queued_generations[0])
            .unwrap(),
        SOURCE,
        "the real queue writer must omit an absent origin"
    );
}
