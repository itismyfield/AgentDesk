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
            queued_generation: 1,
            source_message_ids: vec![message],
            source_message_queued_generations: vec![
                SourceMessageQueuedGeneration::user_instruction(message, 1),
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
        let queued = Self {
            _db: db,
            shared,
            channel,
        };
        let channel = ChannelId::new(channel);
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &queued.shared.mailbox(channel),
            channel,
            head,
            &queued.persistence(),
        )
        .await
        .unwrap();
        queued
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
}
