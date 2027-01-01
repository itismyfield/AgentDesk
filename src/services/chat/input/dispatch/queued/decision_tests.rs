use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::turn_orchestrator::{InterventionMode, SourceMessageQueuedGeneration};
use poise::serenity_prelude as serenity;

const ACTOR: u64 = 7;

fn entry(message: u64, origin: Option<String>, (actor, text): (u64, &str)) -> Intervention {
    let message = MessageId::new(message);
    let mut source = SourceMessageQueuedGeneration::user_instruction(message, 1);
    source.origin_id = origin;
    Intervention {
        author_id: UserId::new(actor),
        author_is_bot: false,
        message_id: message,
        queued_generation: 1,
        source_message_ids: vec![message],
        source_message_queued_generations: vec![source],
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

#[tokio::test]
async fn held_input_wakes_when_its_blocked_route_changes_pg() {
    use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
    use crate::services::chat::pg_wakeup;
    let _root = crate::services::chat::status::test_support::isolated_runtime_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    static WOKEN: tokio::sync::Notify = tokio::sync::Notify::const_new();
    std::sync::Arc::get_mut(&mut shared).unwrap().owner_wake = |_, at| {
        if at.get() == 1_500_000_000_008_997 {
            WOKEN.notify_one();
        }
    };
    let http = std::sync::Arc::new(serenity::Http::new("Bot blocked-route-test"));
    let deps = crate::services::chat::queue::transport::IntakeDeps {
        io: crate::services::chat::outbound::channel::turn_io(&http),
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &shared,
        token: "blocked-route-test",
    };
    let channel = ChannelId::new(1_500_000_000_008_997);
    let input = 1_500_000_000_008_998;
    sqlx::query(
        "INSERT INTO remote_agent_requests (request_id, discord_message_id, origin_guild_id,
            origin_channel_id, reply_bot_identity, service, home_node, mailbox, request_text,
            input_digest, accepted_at, deadline_at)
         VALUES (gen_random_uuid(), $1, '1', $2, '1', 's', 'n', 'm', 'x', 'd', NOW(),
            NOW() + INTERVAL '1 hour')",
    )
    .bind(input.to_string())
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let hub = pg_wakeup::listening_for_tests(&pool).await;
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &shared.queue_persistence_context(&ProviderKind::Claude),
            channel,
        )
        .await
        .unwrap();
    let queued = entry(input, None, (ACTOR, "blocked"));
    let original = crate::services::chat::queue::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &queued,
    )
    .unwrap();
    assert!(matches!(
        original.admit(&mailbox).await,
        crate::services::chat::queue::input_owner::admission::Admission::Accepted(_)
    ));
    let (owner, _settled) = OwnerTurn::claimed_for_test(&shared, channel).await;
    let result = start_owner_front(
        &deps,
        (ProviderKind::Claude, channel),
        &queued,
        "owner".into(),
        owner,
    )
    .await;
    assert!(result.unwrap_err().proof().no_key());
    assert!(shared.restart.queue_release_waits.contains_key(&channel));
    assert_eq!(
        mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
            .await
            .unwrap(),
        1
    );
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, status)
         VALUES ('blocked-route', $1, 'claude', 'idle')",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), WOKEN.notified())
        .await
        .expect("a blocked writer's release wakes the queue");
    drop(hub);
    pool.close().await;
    db.drop().await;
}
