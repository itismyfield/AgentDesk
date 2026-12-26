use crate::services::discord::SharedData;
use crate::services::discord::queue_io::backstop_hooks_for_tests::{
    OwnerAnsweredHook, set_owner_answered_hook,
};
use crate::services::discord::queue_io::cancel_backstop_test_support;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::{
    schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

async fn granted(mailbox: &ChannelMailboxHandle) -> bool {
    mailbox
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .is_some_and(|owner| owner.last_grant_number_for_test() != 0))
        })
        .await
        .unwrap()
}

async fn expect_grant(mailbox: &ChannelMailboxHandle, what: &str) {
    crate::test_support::wait::poll_within(
        async || {
            granted(mailbox)
                .await
                .then_some(())
                .ok_or_else(|| "no grant issued".into())
        },
        Duration::from_secs(5),
        what,
    )
    .await
    .unwrap();
}

async fn backlog(shared: &SharedData, provider: &ProviderKind, channel: ChannelId, message: u64) {
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(&shared.queue_persistence_context(provider), channel)
        .await
        .unwrap();
    let original: PendingQueueItem = serde_json::from_value(serde_json::json!({
        "author_id":7,"message_id":message,"channel_id":channel.get(),
        "source_message_ids":[message],"queued_generation":1,"text":"owned front"
    }))
    .unwrap();
    assert!(matches!(
        admit(&mailbox, &original, AdmissionTicket::new()).await,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));
}

async fn adopt_then_wake(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    message: u64,
) {
    backlog(&shared, &provider, channel, message).await;
    schedule_deferred_idle_queue_kickoff(shared, provider, channel, "after_owner");
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn no_backstop_schedules_or_fires_a_kick_at_an_owned_queue() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (owned, plain) = (ChannelId::new(7_676_201), ChannelId::new(7_676_202));
    let provider = ProviderKind::Claude;
    let completion = cancel_backstop_test_support::KickoffCompletion::install(owned);
    schedule_deferred_idle_queue_kickoff(shared.clone(), provider.clone(), owned, "before_owner");
    completion.processed(0, Duration::from_secs(55)).await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(owned), 0);
    adopt_then_wake(shared.clone(), provider.clone(), owned, 76_762_011).await;
    completion.processed(0, Duration::from_secs(55)).await;
    expect_grant(&shared.mailbox(owned), "the owned input gets its grant").await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(owned), 1);
    let other = cancel_backstop_test_support::KickoffCompletion::install(plain);
    schedule_deferred_idle_queue_kickoff(shared.clone(), provider, plain, "unowned");
    other.processed(0, Duration::from_secs(55)).await;
    tokio::time::advance(Duration::from_secs(120)).await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(owned), 1);
    assert_eq!(cancel_backstop_test_support::owner_wakes(plain), 0);
    assert!(shared.mailbox_peek(plain).is_none());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_schedule_coalesced_while_the_owner_check_answers_wakes_the_owner_once() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(7_676_205);
    let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let provider = ProviderKind::Claude;
    let fired = Arc::new(AtomicUsize::new(0));
    let (seen, at) = (fired.clone(), shared.clone());
    let hook: OwnerAnsweredHook = Arc::new(move |owned| {
        let (seen, shared, provider) = (seen.clone(), at.clone(), ProviderKind::Claude);
        Box::pin(async move {
            if owned || seen.fetch_add(1, Ordering::SeqCst) > 0 {
                return;
            }
            adopt_then_wake(shared, provider, channel, 76_762_051).await;
        })
    });
    set_owner_answered_hook(channel, Some(hook));
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider,
        channel,
        "test_release",
    );
    completion.processed(0, Duration::from_secs(55)).await;
    set_owner_answered_hook(channel, None);
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    expect_grant(
        &shared.mailbox(channel),
        "the coalesced schedule woke the adopted owner",
    )
    .await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 1);
    assert!(!shared.restart.deferred_hook_channels.contains_key(&channel));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_coalesced_request_is_acknowledged_only_after_its_own_evaluation() {
    let channel = ChannelId::new(7_676_206);
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let (entered, mut entries) = tokio::sync::mpsc::unbounded_channel();
    let (first, first_release) = tokio::sync::oneshot::channel();
    let (second, second_release) = tokio::sync::oneshot::channel();
    let releases = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
        first_release,
        second_release,
    ])));
    let hook: OwnerAnsweredHook = Arc::new(move |owned| {
        let (entered, releases) = (entered.clone(), releases.clone());
        Box::pin(async move {
            assert!(!owned);
            let release = releases
                .lock()
                .unwrap()
                .pop_front()
                .expect("only two evaluations");
            entered.send(()).unwrap();
            release.await.unwrap();
        })
    });
    set_owner_answered_hook(channel, Some(hook));
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "first",
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(55), entries.recv())
            .await
            .unwrap(),
        Some(())
    );
    assert_eq!(completion.pending_requests(), 1);
    schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, "coalesced");
    assert_eq!(completion.pending_requests(), 2);
    first.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(55), entries.recv())
            .await
            .unwrap(),
        Some(())
    );
    assert_eq!(completion.pending_requests(), 1);
    second.send(()).unwrap();
    completion.processed(0, Duration::from_secs(55)).await;
    set_owner_answered_hook(channel, None);
    assert_eq!(completion.pending_requests(), 0);
    assert_eq!(completion.started_requests(), 2);
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 0);
    assert!(entries.try_recv().is_err());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn owner_wake_rechecks_request_arriving_during_slot_shutdown() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(7_676_208);
    let done = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let shutdown = cancel_backstop_test_support::ShutdownRace::install(channel);
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "first",
    );
    assert!(shutdown.wait(Duration::from_secs(1)).await);
    backlog(&shared, &provider, channel, 76_762_080).await;
    schedule_deferred_idle_queue_kickoff_immediate(shared.clone(), provider, channel, "adopted");
    shutdown.release();
    done.processed(0, Duration::from_secs(1)).await;
    expect_grant(
        &shared.mailbox(channel),
        "the new owner is woken once after shutdown begins",
    )
    .await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 1);
    let queued = shared
        .mailbox(channel)
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .unwrap()
                .snapshot
                .items
                .iter()
                .map(|item| item.message_id)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap();
    assert_eq!(queued, [76_762_080]);
}

#[tokio::test]
async fn held_input_wakes_when_its_hosted_execution_changes_pg() {
    use crate::services::discord::pg_wakeup;
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = ChannelId::new(7_676_210);
    backlog(&shared, &ProviderKind::Claude, channel, 76_762_100).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, status, hosted_execution)
         VALUES ('held-host', $1, 'claude', 'idle', '{\"state\":\"unknown\"}')",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let hub = pg_wakeup::listening_for_tests(&pool).await;
    let wakes = Arc::new(tokio::sync::Notify::new());
    let notified = wakes.clone();
    let previous = cancel_backstop_test_support::set_owner_wake_for_tests(
        channel,
        Some(Arc::new(move || notified.notify_one())),
    );
    let baseline = cancel_backstop_test_support::owner_wakes(channel);
    crate::services::discord::queue_io::QueueReleaseWatch::observe(
        &shared,
        &ProviderKind::Claude,
        channel,
    )
    .arm("held_host");
    sqlx::query("UPDATE sessions SET hosted_execution = NULL WHERE session_key = 'held-host'")
        .execute(&pool)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), wakes.notified())
        .await
        .expect("a host change wakes the held input");
    assert_eq!(
        cancel_backstop_test_support::owner_wakes(channel),
        baseline + 1
    );
    cancel_backstop_test_support::set_owner_wake_for_tests(channel, previous);
    drop((hub, shared));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn held_input_wakes_when_a_worker_becomes_runnable_again_pg() {
    use crate::services::discord::pg_wakeup;
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let channel = ChannelId::new(7_676_211);
    backlog(&shared, &ProviderKind::Claude, channel, 76_762_110).await;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, status, last_heartbeat_at, capabilities)
         SELECT worker, 'online', NOW(), jsonb_build_object('intake_worker',
            '{\"enabled\":true,\"providers\":[\"claude\"]}'::jsonb, 'intake_poller_pg_wakeup', TRUE,
            'intake_poller', jsonb_build_object('claude', (EXTRACT(EPOCH FROM poll) * 1000)::BIGINT))
         FROM (VALUES ('fresh', NOW()), ('stale', NOW() - INTERVAL '2 minutes')) t(worker, poll)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let hub = pg_wakeup::listening_for_tests(&pool).await;
    let wakes = Arc::new(tokio::sync::Notify::new());
    let notified = wakes.clone();
    let previous = cancel_backstop_test_support::set_owner_wake_for_tests(
        channel,
        Some(Arc::new(move || notified.notify_one())),
    );
    let baseline = cancel_backstop_test_support::owner_wakes(channel);
    crate::services::discord::queue_io::QueueReleaseWatch::observe(
        &shared,
        &ProviderKind::Claude,
        channel,
    )
    .arm("worker_not_runnable");
    let polled = async |worker: &str| {
        sqlx::query(
            "UPDATE worker_nodes SET last_heartbeat_at = NOW(), capabilities = jsonb_set(
                capabilities, '{intake_poller,claude}',
                to_jsonb((EXTRACT(EPOCH FROM NOW()) * 1000)::BIGINT))
             WHERE instance_id = $1",
        )
        .bind(worker)
        .execute(&pool)
        .await
        .unwrap();
    };
    polled("fresh").await;
    assert!(
        tokio::time::timeout(Duration::from_millis(500), wakes.notified())
            .await
            .is_err(),
        "a routine heartbeat releases nothing"
    );
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), baseline);
    polled("stale").await;
    tokio::time::timeout(Duration::from_secs(5), wakes.notified())
        .await
        .expect("a poller that turned fresh again wakes the held input");
    assert_eq!(
        cancel_backstop_test_support::owner_wakes(channel),
        baseline + 1
    );
    cancel_backstop_test_support::set_owner_wake_for_tests(channel, previous);
    drop((hub, shared));
    pool.close().await;
    db.drop().await;
}
