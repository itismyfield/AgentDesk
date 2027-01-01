use crate::services::chat::status::test_support::queued_at_generation;
use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId, UserId};
use poise::serenity_prelude as serenity;

use super::clear_channel_session_state;
use super::clear_persist_failure_tests::{queue_len, seed_session};
use crate::domain::provider::ProviderKind;
use crate::services::chat::SharedData;
use crate::services::chat::discord_fixture::make_shared_data_for_tests;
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
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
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
        hydrate(&mailbox, persistence, channel_id).await;
        let effect = shared
            .session_transition_locks
            .lock(channel_id)
            .lock_owned()
            .await;

        let http = Arc::new(serenity::Http::new(""));
        let report = clear_channel_session_state(
            crate::services::chat::outbound::channel::turn_io(&http),
            &shared,
            &provider,
            channel_id,
            "/clear",
        )
        .await
        .expect("the clear goes ahead past the held effect");
        let warning = report.warning().expect("the overtaken effect is warned");
        assert!(warning.contains("기다리지 않고"), "{warning}");
        drop(effect);

        assert_eq!(queue_len(&shared, channel_id).await, 0);
        let restart = ChannelMailboxRegistry::default().handle(channel_id);
        hydrate(&restart, context(&shared, &provider), channel_id).await;
        assert!(!restart.snapshot().await.holds_input());
    });
}
