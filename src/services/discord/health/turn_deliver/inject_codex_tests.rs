use std::fs;
use std::path::PathBuf;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    Intervention, InterventionMode, QueuePersistenceContext, SourceMessageQueuedGeneration,
};

pub(super) struct QueuedCodex {
    _db: crate::db::test_postgres_db::TestPostgresDb,
    pub(super) shared: std::sync::Arc<crate::services::discord::SharedData>,
    pub(super) channel: u64,
    head: Intervention,
}

impl QueuedCodex {
    pub(super) async fn new(channel: u64) -> Self {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool));
        let message = MessageId::new(channel * 100);
        let head = Intervention {
            author_id: UserId::new(1),
            author_is_bot: false,
            message_id: message,
            queued_generation: 0,
            source_message_ids: vec![message],
            source_message_queued_generations: vec![
                SourceMessageQueuedGeneration::user_instruction(message, 0),
            ],
            source_text_segments: Vec::new(),
            text: "status?".into(),
            mode: InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: false,
            pending_uploads: Vec::new(),
        };
        let result = crate::services::discord::mailbox_enqueue_intervention(
            &shared,
            &ProviderKind::Codex,
            ChannelId::new(channel),
            head.clone(),
        )
        .await;
        assert!(result.enqueued && result.persistence_error.is_none());
        Self {
            _db: db,
            shared,
            channel,
            head,
        }
    }

    fn persistence(&self) -> QueuePersistenceContext {
        crate::services::discord::queue_persistence_context(
            &self.shared,
            &ProviderKind::Codex,
            ChannelId::new(self.channel),
        )
    }

    pub(super) fn disk_path(&self) -> PathBuf {
        crate::services::discord::runtime_store::discord_pending_queue_root()
            .unwrap()
            .join("codex")
            .join(self.persistence().token_hash)
            .join(format!("{}.json", self.channel))
    }

    fn disk(&self) -> serde_json::Value {
        serde_json::from_slice(&fs::read(self.disk_path()).unwrap()).unwrap()
    }
}

#[tokio::test(flavor = "current_thread")]
async fn queued_codex_v2_explicit_clear_discards_retained_input_and_marker_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let f = QueuedCodex::new(7_272_201).await;
    let original = f.disk()[0].clone();
    let snapshot = serde_json::json!({
        "version": 2, "items": [], "head_injection": null,
        "retained_inputs": [{
            "input": {"identity": {"primary": original["message_id"],
                "queued_generation": original["queued_generation"],
                "sources": [{"message_id": original["message_id"],
                    "queued_generation": original["queued_generation"]}]},
                "original": original, "phase": "unknown", "attempt": null,
                "payload": null, "confirmation_deadline_ms": 30_000},
            "reason": {"kind": "unconfirmed"},
            "notice": {"kind": "unconfirmed", "enqueued": false}}],
        "terminal_identities": []});
    let bytes = serde_json::to_vec_pretty(&snapshot).unwrap();
    fs::write(f.disk_path(), bytes).unwrap();
    let marker = f.disk_path().with_extension("dispatch");
    let persistence = f.persistence();
    crate::services::turn_orchestrator::save_channel_pending_dispatch_marker(
        &persistence.provider,
        &persistence.token_hash,
        ChannelId::new(f.channel),
        &f.head,
        None,
    )
    .unwrap();
    let cleared = f
        .shared
        .mailbox(ChannelId::new(f.channel))
        .clear(f.persistence())
        .await;
    let after = f.disk();
    assert_eq!(after["version"], 2);
    assert_eq!(after["items"], serde_json::json!([]));
    assert_eq!(after["retained_inputs"], serde_json::json!([]));
    assert!(after["head_injection"].is_null());
    assert!(!marker.exists());
    assert!(cleared.persistence.failed.is_empty());
    assert!(!cleared.persistence.count_unknown);
    assert_eq!(cleared.discarded_message_ids, [f.head.message_id]);
}
