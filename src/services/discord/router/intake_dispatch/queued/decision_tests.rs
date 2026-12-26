use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::turn_orchestrator::{InterventionMode, SourceMessageQueuedGeneration};

const ACTOR: u64 = 7;

fn entry(message: u64, origin: Option<String>, (actor, text): (u64, &str)) -> Intervention {
    let message = serenity::MessageId::new(message);
    let mut source = SourceMessageQueuedGeneration::user_instruction(message, 1);
    source.origin_id = origin;
    Intervention {
        author_id: serenity::UserId::new(actor),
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
    use crate::services::discord::pg_wakeup;
    #[cfg(unix)]
    use crate::services::discord::router::message_handler::OwnerTurn;
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    static WOKEN: tokio::sync::Notify = tokio::sync::Notify::const_new();
    std::sync::Arc::get_mut(&mut shared)
        .unwrap()
        .router_ports
        .owner_wake = |_, at| {
        if at.get() == 1_500_000_000_008_997 {
            WOKEN.notify_one();
        }
    };
    let http = std::sync::Arc::new(serenity::Http::new("Bot blocked-route-test"));
    let deps = super::super::super::message_handler::IntakeDeps {
        http: &http,
        cache: None,
        ctx_for_chained_dispatch: None,
        shared: &shared,
        token: "blocked-route-test",
    };
    let channel = serenity::ChannelId::new(1_500_000_000_008_997);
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
    let original = crate::services::discord::queue_io::input_owner::ingress::original(
        &ProviderKind::Claude,
        channel,
        None,
        &queued,
    )
    .unwrap();
    assert!(matches!(
        original.admit(&mailbox).await,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));
    #[cfg(unix)]
    {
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
    }
    #[cfg(not(unix))]
    {
        let release = QueueReleaseWatch::observe(&shared, &ProviderKind::Claude, channel);
        let submission = queued_submission(
            ProviderKind::Claude,
            channel,
            &queued,
            (queued.author_id, "owner".into()),
        );
        assert!(matches!(
            admit_text_intake(&deps, &submission).await,
            IntakeAdmission::WriterBlocked {
                cause: "local_input_excluded",
                ..
            }
        ));
        release.arm("queued_route_released");
    }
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
    #[cfg(unix)]
    tokio::time::timeout(std::time::Duration::from_secs(5), WOKEN.notified())
        .await
        .expect("a blocked writer's release wakes the queue");
    #[cfg(not(unix))]
    {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while shared.restart.queue_release_waits.contains_key(&channel) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("blocked route release observed");
        assert_eq!(
            mailbox
                .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.len()))
                .await
                .unwrap(),
            1
        );
        assert!(mailbox.cancel_token().await.unwrap().is_none());
    }
    drop(hub);
    pool.close().await;
    db.drop().await;
}
