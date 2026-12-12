use std::sync::Arc;

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::{SharedData, queue_reactions, turn_view_reconciler};
use crate::services::turn_orchestrator::{QueueExitEvent, SourceMessageQueuedGeneration};

fn effective_queued_generation(shared: &SharedData, generation: u64) -> u64 {
    if generation == 0 {
        shared.restart.current_generation
    } else {
        generation
    }
}

pub async fn note_added_current(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    source: &'static str,
) -> bool {
    turn_view_reconciler::note_intake_queue_marker_added_current(
        shared, http, channel_id, message_id, emoji, source,
    )
    .await
}

pub async fn note_added_queued_generation(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    generation: u64,
    source: &'static str,
) -> bool {
    let generation = effective_queued_generation(shared, generation);
    turn_view_reconciler::note_intake_queue_marker_added(
        shared, http, channel_id, message_id, generation, emoji, source,
    )
    .await
}

pub async fn note_removed_current(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    source: &'static str,
) {
    turn_view_reconciler::note_intake_queue_marker_removed_current(
        shared, http, channel_id, message_id, emoji, source,
    )
    .await;
}

pub async fn note_exit_feedback_added(
    shared: &SharedData,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
) {
    let target = turn_view_reconciler::TurnViewTarget::intake_user_message(channel_id, message_id);
    shared
        .turn_view_reconciler
        .note_untracked_reaction_added(
            shared,
            target,
            turn_view_reconciler::TurnViewIdentity::IntakeHttp(http.clone()),
            emoji,
            "queue_exit_feedback_reaction",
        )
        .await;
}

async fn note_removed_via_shared_generation(
    shared: &SharedData,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    generation: u64,
    source: &'static str,
) {
    let generation = effective_queued_generation(shared, generation);
    let target = turn_view_reconciler::TurnViewTarget::intake_user_message(channel_id, message_id);
    let owner =
        turn_view_reconciler::turn_view_owner_for_message(channel_id, message_id, generation);
    shared
        .turn_view_reconciler
        .note_queue_marker_removed(
            shared,
            target,
            owner,
            turn_view_reconciler::TurnViewIdentity::IntakeShared,
            emoji,
            source,
        )
        .await;
}

pub async fn note_removed_queued_generation(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    message_id: MessageId,
    emoji: char,
    generation: u64,
    source: &'static str,
) {
    let generation = effective_queued_generation(shared, generation);
    turn_view_reconciler::note_intake_queue_marker_removed(
        shared, http, channel_id, message_id, generation, emoji, source,
    )
    .await;
}

pub(in crate::services::discord) async fn drain_queue_exit_markers(
    shared: &SharedData,
    _http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    queue_exit_events: &[&QueueExitEvent],
) {
    for event in queue_exit_events {
        let source_generations = event.intervention.source_message_queued_generations();
        let is_standalone = source_generations.len() <= 1;
        for source_generation in &source_generations {
            for emoji in queue_reactions::drain_reactions_for_queue_exit(is_standalone) {
                note_removed_via_shared_generation(
                    shared,
                    channel_id,
                    source_generation.message_id,
                    *emoji,
                    source_generation.queued_generation,
                    "queue_exit_feedback",
                )
                .await;
            }
        }
    }
}

pub async fn drain_dispatched_queue_markers(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    head_message_id: MessageId,
    sources: &[SourceMessageQueuedGeneration],
) {
    if let Some(head_generation) = sources
        .iter()
        .find(|source| source.message_id == head_message_id)
        .map(|source| source.queued_generation)
    {
        turn_view_reconciler::note_intake_turn_started(
            shared,
            http,
            channel_id,
            head_message_id,
            effective_queued_generation(shared, head_generation),
            "dispatch_queued_turn_started",
        )
        .await;
    }
    let source = "dispatch_queued_turn_marker_clear";
    drain_pending_markers(shared, http, channel_id, head_message_id, sources, source).await;
}

pub(in crate::services::discord) async fn start_and_drain_kickoff_markers(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    head_message_id: MessageId,
    sources: &[SourceMessageQueuedGeneration],
) {
    turn_view_reconciler::note_intake_turn_started_current(
        shared,
        http,
        channel_id,
        head_message_id,
        "idle_kickoff_queued_turn_started",
    )
    .await;
    let source = "idle_kickoff_queue_marker_clear";
    drain_pending_markers(shared, http, channel_id, head_message_id, sources, source).await;
}

async fn drain_pending_markers(
    shared: &Arc<SharedData>,
    http: &Arc<serenity::http::Http>,
    channel_id: ChannelId,
    head_message_id: MessageId,
    sources: &[SourceMessageQueuedGeneration],
    source: &'static str,
) {
    for source_generation in sources {
        for emoji in queue_reactions::QUEUE_PENDING_REACTION_EMOJIS {
            if emoji == queue_reactions::QUEUE_STANDALONE_PENDING_REACTION
                && source_generation.message_id == head_message_id
            {
                continue;
            }
            note_removed_queued_generation(
                shared,
                http,
                channel_id,
                source_generation.message_id,
                emoji,
                source_generation.queued_generation,
                source,
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use poise::serenity_prelude as serenity;
    use serenity::{ChannelId, MessageId};

    use super::*;

    fn persisted_path(channel_id: ChannelId, message_id: MessageId) -> std::path::PathBuf {
        super::super::runtime_store::discord_turn_view_reconciler_root()
            .expect("turn view reconciler root")
            .join("intake_user_message")
            .join(format!("{}-{}.json", channel_id.get(), message_id.get()))
    }

    fn remove_persisted(channel_id: ChannelId, message_id: MessageId) {
        let path = persisted_path(channel_id, message_id);
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            panic!(
                "failed to clear persisted test state {}: {error}",
                path.display()
            );
        }
    }

    fn write_persisted_v1_queue(
        shared: &SharedData,
        channel_id: ChannelId,
        message_id: MessageId,
        generation: u64,
    ) {
        let path = persisted_path(channel_id, message_id);
        std::fs::create_dir_all(path.parent().expect("persisted target parent"))
            .expect("create persisted target parent");
        std::fs::write(
            path,
            serde_json::json!({
                "version": 1,
                "provider": shared.provider.as_str(),
                "kind": "intake_user_message",
                "channel_id": channel_id.get(),
                "message_id": message_id.get(),
                "owner_generation": generation,
                "owner_turn_id": format!("discord:{}:{}", channel_id.get(), message_id.get()),
                "applied": "queued",
                "identity_label": "intake",
                "token_hash": shared.token_hash.clone(),
            })
            .to_string(),
        )
        .expect("write persisted v1 queue state");
    }

    struct ScopedRuntimeRoot {
        _lock: std::sync::MutexGuard<'static, ()>,
        _temp: tempfile::TempDir,
        prev: Option<std::ffi::OsString>,
    }

    impl Drop for ScopedRuntimeRoot {
        fn drop(&mut self) {
            unsafe {
                match self.prev.take() {
                    Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                    None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
                }
            }
        }
    }

    #[must_use]
    fn scoped_runtime_root() -> ScopedRuntimeRoot {
        let lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
        let temp = tempfile::tempdir().expect("create temp runtime dir for queue marker test");
        unsafe {
            std::env::set_var(
                "AGENTDESK_ROOT_DIR",
                temp.path().to_str().expect("temp path must be valid utf-8"),
            );
        }
        ScopedRuntimeRoot {
            _lock: lock,
            _temp: temp,
            prev,
        }
    }

    #[tokio::test]
    async fn merged_and_reconcile_markers_add_and_remove_through_reconciler() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_151);
        let cases = [
            (
                MessageId::new(100_000_000_000_152),
                queue_reactions::QUEUE_MERGED_PENDING_REACTION,
                "test_merged_marker",
            ),
            (
                MessageId::new(100_000_000_000_153),
                queue_reactions::QUEUE_RECONCILE_PENDING_REACTION,
                "test_reconcile_marker",
            ),
        ];

        for (message_id, emoji, source) in cases {
            remove_persisted(channel_id, message_id);

            note_added_current(&shared, &http, channel_id, message_id, emoji, source).await;
            assert!(persisted_path(channel_id, message_id).exists());
            assert!(
                shared.turn_view_reconciler.ops().iter().any(|op| {
                    op.target.channel_id == channel_id
                        && op.target.message_id == message_id
                        && op.add
                        && op.emoji == emoji
                }),
                "{emoji} queue marker add must be reconciler-owned"
            );

            note_removed_current(
                &shared,
                &http,
                channel_id,
                message_id,
                emoji,
                "test_marker_remove",
            )
            .await;
            assert!(!persisted_path(channel_id, message_id).exists());
            assert!(
                shared.turn_view_reconciler.ops().iter().any(|op| {
                    op.target.channel_id == channel_id
                        && op.target.message_id == message_id
                        && !op.add
                        && op.emoji == emoji
                }),
                "{emoji} queue marker removal must be reconciler-owned"
            );
        }
    }

    #[tokio::test]
    async fn queue_exit_feedback_reactions_use_reconciler_untracked_path() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_161);
        let cases = [
            (MessageId::new(100_000_000_000_162), '🚫'),
            (MessageId::new(100_000_000_000_163), '⌛'),
            (MessageId::new(100_000_000_000_164), '⏏'),
        ];

        for (message_id, emoji) in cases {
            remove_persisted(channel_id, message_id);
            note_exit_feedback_added(&shared, &http, channel_id, message_id, emoji).await;

            assert!(
                shared.turn_view_reconciler.ops().iter().any(|op| {
                    op.target.channel_id == channel_id
                        && op.target.message_id == message_id
                        && op.add
                        && op.emoji == emoji
                }),
                "{emoji} queue-exit feedback must be emitted by the reconciler"
            );
            assert!(
                !persisted_path(channel_id, message_id).exists(),
                "queue-exit feedback is untracked and must not create durable queue state"
            );
        }
    }

    #[tokio::test]
    async fn dispatch_drain_mailbox_marker_discards_persisted_queued_state() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_171);
        let source_a = MessageId::new(100_000_000_000_172);
        remove_persisted(channel_id, source_a);

        turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            source_a,
            53,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_queued_source_a",
        )
        .await;
        assert!(persisted_path(channel_id, source_a).exists());

        note_removed_queued_generation(
            &shared,
            &http,
            channel_id,
            source_a,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            53,
            "test_dispatch_queued_turn_marker_clear",
        )
        .await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(
            ops.iter().any(|op| op.target.channel_id == channel_id
                && op.target.message_id == source_a
                && !op.add
                && op.emoji == '📬'),
            "dispatch drain must remove the visible mailbox marker through the reconciler"
        );
        assert!(
            !persisted_path(channel_id, source_a).exists(),
            "dispatch drain must discard the persisted queued state atomically"
        );
    }

    #[tokio::test]
    async fn regression_4049_stale_dispatch_drain_generation_preserves_newer_queued_state() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_181);
        let source = MessageId::new(100_000_000_000_182);
        let stale_head = MessageId::new(100_000_000_000_183);
        remove_persisted(channel_id, source);

        turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            source,
            54,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_fresh_queued_source",
        )
        .await;
        assert!(persisted_path(channel_id, source).exists());
        let ops_after_queue = shared.turn_view_reconciler.ops().len();
        let persisted_before = std::fs::read(persisted_path(channel_id, source)).unwrap();

        drain_dispatched_queue_markers(
            &shared,
            &http,
            channel_id,
            stale_head,
            &[SourceMessageQueuedGeneration::new(source, 53)],
        )
        .await;

        assert!(
            shared.turn_view_reconciler.ops()[ops_after_queue..]
                .iter()
                .all(|op| !op.add && op.emoji == '📥'),
            "stale dispatch drain may remove legacy marks but must preserve the newer queue marker"
        );
        assert_eq!(
            std::fs::read(persisted_path(channel_id, source)).unwrap(),
            persisted_before,
            "stale dispatch drain must preserve newer persisted queued state"
        );
    }

    #[tokio::test]
    async fn dispatch_and_kickoff_promote_head_then_drain_only_matching_merged_generations() {
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_221);
        let head = MessageId::new(100_000_000_000_222);
        let merged = MessageId::new(100_000_000_000_223);
        let requeued = MessageId::new(100_000_000_000_224);
        let sources = [
            SourceMessageQueuedGeneration::new(merged, 62),
            SourceMessageQueuedGeneration::new(head, 63),
            SourceMessageQueuedGeneration::new(requeued, 61),
        ];

        for (kickoff, expected_generation) in [(false, 63), (true, 64)] {
            let _root = scoped_runtime_root();
            let mut shared = crate::services::discord::make_shared_data_for_tests();
            Arc::get_mut(&mut shared)
                .unwrap()
                .restart
                .current_generation = 64;
            for (message_id, generation) in [(head, 63), (merged, 62), (requeued, 64)] {
                assert!(
                    note_added_queued_generation(
                        &shared,
                        &http,
                        channel_id,
                        message_id,
                        queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
                        generation,
                        "test_seed_queued_input",
                    )
                    .await
                );
            }
            assert!(persisted_path(channel_id, merged).exists());
            let newer_path = persisted_path(channel_id, requeued);
            let newer = std::fs::read(&newer_path).unwrap();
            let before = shared.turn_view_reconciler.ops().len();

            if kickoff {
                start_and_drain_kickoff_markers(&shared, &http, channel_id, head, &sources).await;
            } else {
                drain_dispatched_queue_markers(&shared, &http, channel_id, head, &sources).await;
            }

            let ops = shared.turn_view_reconciler.ops();
            assert_eq!(
                ops[before..]
                    .iter()
                    .map(|op| (op.target.message_id, op.add, op.emoji))
                    .collect::<Vec<_>>(),
                [
                    (head, false, '📬'),
                    (head, true, '⏳'),
                    (merged, false, '📬'),
                    (merged, false, '🔄'),
                    (merged, false, '📥'),
                    (head, false, '📥'),
                    (requeued, false, '📥'),
                ],
                "kickoff={kickoff}"
            );
            let pending: serde_json::Value =
                serde_json::from_slice(&std::fs::read(persisted_path(channel_id, head)).unwrap())
                    .unwrap();
            assert_eq!(pending["applied"], "pending");
            assert_eq!(pending["owner_generation"], expected_generation);
            assert!(!persisted_path(channel_id, merged).exists());
            assert_eq!(std::fs::read(newer_path).unwrap(), newer);
        }
    }

    #[tokio::test]
    async fn regression_4049_dispatch_drain_promotes_anchor_before_merged_marker_cleanup() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_191);
        let head = MessageId::new(100_000_000_000_192);
        remove_persisted(channel_id, head);

        turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            head,
            61,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_anchor_queued",
        )
        .await;
        let ops_after_queue = shared.turn_view_reconciler.ops();
        assert_eq!(ops_after_queue.len(), 1);
        assert!(ops_after_queue[0].add && ops_after_queue[0].emoji == '📬');
        assert!(persisted_path(channel_id, head).exists());

        drain_dispatched_queue_markers(
            &shared,
            &http,
            channel_id,
            head,
            &[SourceMessageQueuedGeneration::new(head, 61)],
        )
        .await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(!ops[1].add && ops[1].emoji == '📬');
        assert!(ops[2].add && ops[2].emoji == '⏳');
        let mut visible = Vec::new();
        for op in ops.iter().filter(|op| op.target.message_id == head) {
            if op.add {
                if !visible.contains(&op.emoji) {
                    visible.push(op.emoji);
                }
            } else {
                visible.retain(|emoji| *emoji != op.emoji);
            }
        }
        assert_eq!(visible, ['⏳'], "pending survives legacy marker cleanup");
        assert!(persisted_path(channel_id, head).exists());
        assert_eq!(
            ops.iter().filter(|op| op.add && op.emoji == '⏳').count(),
            1,
            "live dispatch promotion must add the pending hourglass after removing the queue marker"
        );
        let persisted: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(persisted_path(channel_id, head)).expect("pending state"),
        )
        .expect("parse pending state");
        assert_eq!(persisted["applied"], "pending");

        use turn_view_reconciler::{TurnViewDelivery, TurnViewReconciler};
        let mut retry_shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut retry_shared)
            .expect("unshared test fixture")
            .turn_view_reconciler = TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Delivered,
        ]);
        let retry_head = MessageId::new(head.get() + 1);
        turn_view_reconciler::note_intake_queue_marker_added(
            &retry_shared,
            &http,
            channel_id,
            retry_head,
            61,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_retry_queued",
        )
        .await;
        let path = persisted_path(channel_id, retry_head);
        let queued_before = std::fs::read(&path).expect("queued state before failed start");
        drain_dispatched_queue_markers(
            &retry_shared,
            &http,
            channel_id,
            retry_head,
            &[SourceMessageQueuedGeneration::new(retry_head, 61)],
        )
        .await;
        assert_eq!(
            std::fs::read(&path).expect("failed start must keep queued state"),
            queued_before
        );
        let ops = retry_shared.turn_view_reconciler.ops();
        assert!(ops[2].add && ops[2].emoji == '⏳');
        assert!(ops[3].add && ops[3].emoji == '📬');
        assert!(
            ops[4..].iter().all(|op| op.add || op.emoji != '📬'),
            "drain must preserve the queue marker restored after start delivery failed"
        );
    }

    #[tokio::test]
    async fn persisted_v1_dispatch_promotion_clears_orphan_queue_marker() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_195);
        let head = MessageId::new(100_000_000_000_196);
        const GENERATION: u64 = 63;
        write_persisted_v1_queue(&shared, channel_id, head, GENERATION);

        drain_dispatched_queue_markers(
            &shared,
            &http,
            channel_id,
            head,
            &[SourceMessageQueuedGeneration::new(head, GENERATION)],
        )
        .await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(
            ops.iter()
                .any(|op| op.target.message_id == head && !op.add && op.emoji == '📬'),
            "v1 dispatch promotion must remove the legacy queue marker"
        );
        assert!(
            ops.iter()
                .all(|op| op.target.message_id != head || op.emoji != '⏳' || op.add),
            "legacy drain must preserve the promoted pending marker"
        );
        assert_eq!(
            ops.iter()
                .filter(|op| op.target.message_id == head && op.add && op.emoji == '⏳')
                .count(),
            1,
            "v1 dispatch promotion must install pending state after cleanup"
        );
        assert!(
            ops.iter()
                .position(|op| op.target.message_id == head && !op.add && op.emoji == '📬')
                < ops
                    .iter()
                    .position(|op| op.target.message_id == head && op.add && op.emoji == '⏳'),
            "legacy cleanup must precede pending promotion"
        );
        let persisted: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(persisted_path(channel_id, head)).expect("pending state"),
        )
        .expect("parse pending state");
        assert_eq!(persisted["applied"], "pending");
        assert_eq!(persisted["version"], 1);
    }

    #[tokio::test]
    async fn persisted_v1_kickoff_promotion_clears_orphan_queue_marker() {
        let _root = scoped_runtime_root();
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        const QUEUED_GENERATION: u64 = 63;
        const RESTARTED_GENERATION: u64 = 64;
        Arc::get_mut(&mut shared)
            .expect("unshared test state")
            .restart
            .current_generation = RESTARTED_GENERATION;
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_197);
        let head = MessageId::new(100_000_000_000_198);
        let queued_generation = QUEUED_GENERATION;
        write_persisted_v1_queue(&shared, channel_id, head, queued_generation);

        start_and_drain_kickoff_markers(
            &shared,
            &http,
            channel_id,
            head,
            &[SourceMessageQueuedGeneration::new(head, queued_generation)],
        )
        .await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(
            ops.iter()
                .any(|op| op.target.message_id == head && !op.add && op.emoji == '📬'),
            "v1 idle kickoff must remove the legacy queue marker"
        );
        assert!(
            ops.iter()
                .all(|op| op.target.message_id != head || op.emoji != '⏳' || op.add),
            "legacy drain must preserve the kickoff pending marker"
        );
        assert_eq!(
            ops.iter()
                .filter(|op| op.target.message_id == head && op.add && op.emoji == '⏳')
                .count(),
            1,
            "v1 idle kickoff must install pending state after cleanup"
        );
    }

    #[tokio::test]
    async fn regression_4049_merged_non_anchor_cancel_cleans_persisted_state() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_201);
        let source_a = MessageId::new(100_000_000_000_202);
        let head_b = MessageId::new(100_000_000_000_203);
        remove_persisted(channel_id, source_a);
        remove_persisted(channel_id, head_b);

        turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            source_a,
            62,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_merged_source_a",
        )
        .await;
        assert!(persisted_path(channel_id, source_a).exists());

        drain_dispatched_queue_markers(
            &shared,
            &http,
            channel_id,
            head_b,
            &[
                SourceMessageQueuedGeneration::new(source_a, 62),
                SourceMessageQueuedGeneration::new(head_b, 62),
            ],
        )
        .await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(
            ops.iter()
                .any(|op| op.target.message_id == source_a && !op.add && op.emoji == '📬'),
            "merged non-anchor source must receive owner-aware queued cancel"
        );
        assert!(
            !persisted_path(channel_id, source_a).exists(),
            "merged non-anchor source cancel must remove persisted queued state"
        );
    }

    #[tokio::test]
    async fn regression_4049_cross_generation_merged_source_exit_clears_each_owner() {
        let _root = scoped_runtime_root();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let http = Arc::new(serenity::Http::new("Bot test-token"));
        let channel_id = ChannelId::new(100_000_000_000_211);
        let source_a = MessageId::new(100_000_000_000_212);
        let source_b = MessageId::new(100_000_000_000_213);
        remove_persisted(channel_id, source_a);
        remove_persisted(channel_id, source_b);

        turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            source_a,
            71,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_cross_generation_source_a",
        )
        .await;
        turn_view_reconciler::note_intake_queue_marker_added(
            &shared,
            &http,
            channel_id,
            source_b,
            72,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "test_seed_cross_generation_source_b",
        )
        .await;
        assert!(persisted_path(channel_id, source_a).exists());
        assert!(persisted_path(channel_id, source_b).exists());

        let intervention = crate::services::turn_orchestrator::Intervention {
            author_id: serenity::UserId::new(71),
            author_is_bot: false,
            message_id: source_b,
            queued_generation: 72,
            source_message_ids: vec![source_a, source_b],
            source_message_queued_generations: vec![
                SourceMessageQueuedGeneration::new(source_a, 71),
                SourceMessageQueuedGeneration::new(source_b, 72),
            ],
            source_text_segments: Vec::new(),
            text: "merged cross-generation".to_string(),
            mode: crate::services::turn_orchestrator::InterventionMode::Soft,
            created_at: std::time::Instant::now(),
            reply_context: None,
            has_reply_boundary: false,
            merge_consecutive: true,
            pending_uploads: Vec::new(),
        };
        let event = crate::services::turn_orchestrator::QueueExitEvent {
            intervention,
            kind: crate::services::turn_orchestrator::QueueExitKind::Cancelled,
        };
        drain_queue_exit_markers(&shared, &http, channel_id, &[&event]).await;

        let ops = shared.turn_view_reconciler.ops();
        assert!(
            ops.iter()
                .any(|op| op.target.message_id == source_a && !op.add && op.emoji == '📬'),
            "source A must be cleared with generation 71"
        );
        assert!(
            ops.iter()
                .any(|op| op.target.message_id == source_b && !op.add && op.emoji == '📬'),
            "source B must be cleared with generation 72"
        );
        assert!(
            !persisted_path(channel_id, source_a).exists(),
            "source A persisted queued state must be gone"
        );
        assert!(
            !persisted_path(channel_id, source_b).exists(),
            "source B persisted queued state must be gone"
        );
    }
}
