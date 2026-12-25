//! A /clear that meets a pane effect holding the session transition waits the usual window, then
//! goes ahead with a warning and discards the live queued head, never refusing.

use crate::services::discord::health::test_support::queued_at_generation;
use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId, UserId};

use super::clear_channel_session_state;
use super::clear_persist_failure_tests::{queue_len, seed_session};
use crate::services::discord::{SharedData, make_shared_data_for_tests};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::queued_head::{
    HeadPhase,
    root_test_support::{hydrate, plant_head},
};
use crate::services::turn_orchestrator::{
    ChannelMailboxRegistry, Intervention, QueuePersistenceContext, SourceMessageQueuedGeneration,
};

fn person(id: u64, author: u64) -> Intervention {
    let source = SourceMessageQueuedGeneration::user_instruction(MessageId::new(id), 5);
    Intervention {
        author_id: UserId::new(author),
        source_message_queued_generations: vec![source],
        text: format!("queued {id}"),
        merge_consecutive: true,
        ..queued_at_generation(id, 5)
    }
}

fn context(shared: &SharedData, provider: &ProviderKind) -> QueuePersistenceContext {
    QueuePersistenceContext::new(provider, &shared.token_hash, None)
}

#[test]
fn a_clear_overtakes_a_held_pane_effect_and_discards_the_live_head() {
    let root = tempfile::tempdir().expect("scratch runtime root");
    let _env = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let provider = ProviderKind::Antigravity;
    let channel_id = ChannelId::new(6_995_101);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("test runtime");
    runtime.block_on(async {
        let shared = make_shared_data_for_tests();
        seed_session(&shared, channel_id).await;
        let mailbox = shared.mailbox(channel_id);
        let items = [person(6_995_102, 7), person(6_995_103, 8)];
        let persistence = context(&shared, &provider);
        plant_head(
            &persistence,
            channel_id,
            &items,
            HeadPhase::MayHaveSent,
            &[],
        );
        hydrate(&mailbox, persistence).await;
        let effect = shared
            .session_transition_locks
            .lock(channel_id)
            .lock_owned()
            .await;

        let http = Arc::new(serenity::Http::new(""));
        let report = clear_channel_session_state(&http, &shared, &provider, channel_id, "/clear")
            .await
            .expect("the clear goes ahead past the held effect");
        assert!(report.transition_busy, "{report:?}");
        let warning = report.warning().expect("the overtaken effect is warned");
        assert!(warning.contains("기다리지 않고"), "{warning}");
        drop(effect);

        assert_eq!(queue_len(&shared, channel_id).await, 0);
        let restart = ChannelMailboxRegistry::default().handle(channel_id);
        let hydrated = restart
            .hydrate_pending_queue_from_disk(context(&shared, &provider))
            .await;
        assert_eq!(hydrated.persistence_error, None);
        assert!(restart.snapshot().await.intervention_queue.is_empty());
    });
}
