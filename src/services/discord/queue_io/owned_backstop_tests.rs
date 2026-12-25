use std::sync::atomic::{AtomicUsize, Ordering};

use crate::services::discord::queue_io::backstop_hooks_for_tests::{
    OwnerAnsweredHook, set_owner_answered_hook,
};
use crate::services::discord::queue_io::cancel_backstop_test_support;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::{
    schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
};
use crate::services::discord::{IdleQueueKickoffChannelOutcome, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, ChannelMailboxRegistry, PendingQueueItem,
};
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;
use std::time::Duration;

/// Counts every kick a backstop fires at `channel`; no kick runs past the count.
fn kicks(channel: ChannelId) -> (Arc<AtomicUsize>, impl Drop) {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |_, _, at, _| {
            let seen = seen.clone();
            Box::pin(async move {
                if at == channel {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
                Some(IdleQueueKickoffChannelOutcome::default())
            })
        },
    ));
    (count, hook)
}

/// Whether the drive granted a front, even if its handoff has already settled.
async fn granted(mailbox: &ChannelMailboxHandle) -> bool {
    let read = mailbox.v2_request(|slot| {
        Ok(slot
            .as_ref()
            .is_some_and(|owner| owner.last_grant_number_for_test() != 0))
    });
    read.await.unwrap()
}

async fn expect_grant(mailbox: &ChannelMailboxHandle, what: &str) {
    crate::test_support::wait::poll_within(
        async || {
            granted(mailbox)
                .await
                .then_some(())
                .ok_or_else(|| "no grant issued".into())
        },
        std::time::Duration::from_secs(5),
        what,
    )
    .await
    .unwrap();
}

fn owned_file(channel: ChannelId) -> std::path::PathBuf {
    crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join(format!("claude/owned-backstop/{channel}.json"))
}

async fn admit_front(mailbox: &ChannelMailboxHandle, channel: ChannelId, message: u64) {
    let original: PendingQueueItem =
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":message,
            "channel_id":channel.get(),"source_message_ids":[message],"queued_generation":1,
            "text":"owned front"}))
        .unwrap();
    assert!(matches!(
        admit(mailbox, &original, AdmissionTicket::new()).await,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));
}

async fn backlog(shared: &SharedData, provider: &ProviderKind, channel: ChannelId, message: u64) {
    let context =
        crate::services::discord::queue_dispatch::persistence_context(shared, provider, channel);
    shared
        .mailbox(channel)
        .replace_queue(
            vec![ChannelMailboxRegistry::queued_for_test(message)],
            context,
        )
        .await;
}

async fn adopt_then_wake(
    shared: Arc<SharedData>,
    provider: ProviderKind,
    channel: ChannelId,
    message: u64,
) {
    let mailbox = shared.mailbox(channel);
    let context =
        crate::services::discord::queue_dispatch::persistence_context(&shared, &provider, channel);
    mailbox.replace_queue(Vec::new(), context).await;
    mailbox
        .v2_ensure(owned_file(channel), "owned-backstop".into())
        .await
        .unwrap();
    admit_front(&mailbox, channel, message).await;
    schedule_deferred_idle_queue_kickoff(shared, provider, channel, "after_owner");
}

async fn start_event(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    completion: &cancel_backstop_test_support::KickoffCompletion,
) {
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "test_release",
    );
    completion.processed(0, Duration::from_secs(55)).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn no_backstop_schedules_or_fires_a_kick_at_an_owned_queue() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (owned, plain) = (ChannelId::new(7_676_201), ChannelId::new(7_676_202));
    let provider = ProviderKind::Claude;
    let completion = cancel_backstop_test_support::KickoffCompletion::install(owned);
    let (owned_kicks, hook) = kicks(owned);
    schedule_deferred_idle_queue_kickoff(shared.clone(), provider.clone(), owned, "before_owner");
    tokio::task::yield_now().await;
    let mailbox = shared.mailbox(owned);
    mailbox
        .v2_adopt(owned_file(owned), "owned-backstop".into())
        .await
        .unwrap();
    admit_front(&mailbox, owned, 76_762_011).await;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(
        owned_kicks.load(Ordering::SeqCst),
        0,
        "the earlier schedule fired nothing"
    );
    completion
        .processed(0, std::time::Duration::from_secs(55))
        .await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    expect_grant(&mailbox, "the release request crosses the owner adoption").await;
    let wakes = cancel_backstop_test_support::owner_wakes(owned);
    assert_eq!(wakes, 1, "and only one actual owner wake");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(owned_kicks.load(Ordering::SeqCst), 0);
    drop(hook);
    let (plain_kicks, _hook) = kicks(plain);
    schedule_deferred_idle_queue_kickoff(shared.clone(), provider, plain, "unowned");
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert!(plain_kicks.load(Ordering::SeqCst) >= 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_schedule_coalesced_during_the_slow_cycles_kick_wakes_the_new_owner() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(7_676_204);
    let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let provider = ProviderKind::Claude;
    backlog(&shared, &provider, channel, 76_762_040).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let hook = Arc::new(move |shared: Arc<SharedData>, provider, at, _| {
        let seen = seen.clone();
        Box::pin(async move {
            if at != channel {
                return None;
            }
            seen.fetch_add(1, Ordering::SeqCst);
            adopt_then_wake(shared, provider, at, 76_762_041).await;
            Some(IdleQueueKickoffChannelOutcome::default())
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
    });
    let _hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(hook);
    start_event(&shared, &provider, channel, &completion).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the legacy event kicked once"
    );
    let mailbox = shared.mailbox(channel);
    expect_grant(&mailbox, "the coalesced schedule woke the owner").await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 1);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_schedule_coalesced_while_the_owner_check_answers_wakes_the_owner_once() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(7_676_205);
    let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let provider = ProviderKind::Claude;
    backlog(&shared, &provider, channel, 76_762_050).await;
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
    start_event(&shared, &provider, channel, &completion).await;
    set_owner_answered_hook(channel, None);
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "the owner check answered once unowned"
    );
    let mailbox = shared.mailbox(channel);
    expect_grant(&mailbox, "the coalesced schedule woke the owner").await;
    let wakes = cancel_backstop_test_support::owner_wakes(channel);
    assert_eq!(wakes, 1, "one schedule is one actual owner wake");
    assert!(
        !shared.restart.deferred_hook_channels.contains_key(&channel),
        "the slot was released with nothing left"
    );
}

/// Finishing the first kick cannot acknowledge a request that arrived during that kick.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_coalesced_request_is_acknowledged_only_after_its_own_evaluation() {
    let channel = ChannelId::new(7_676_206);
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    backlog(&shared, &provider, channel, channel.get() * 10).await;
    let completion = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let (entered, mut entries) = tokio::sync::mpsc::unbounded_channel();
    let (first, first_release) = tokio::sync::oneshot::channel();
    let (second, second_release) = tokio::sync::oneshot::channel();
    let releases = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
        first_release,
        second_release,
    ])));
    let hook = Arc::new(move |_: Arc<SharedData>, _, at, _| {
        let (entered, releases) = (entered.clone(), releases.clone());
        Box::pin(async move {
            if at != channel {
                return None;
            }
            let release = releases
                .lock()
                .unwrap()
                .pop_front()
                .expect("only two kicks");
            entered.send(()).unwrap();
            release.await.unwrap();
            Some(IdleQueueKickoffChannelOutcome::default())
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
    });
    let _hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(hook);
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "first",
    );
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(55), entries.recv())
            .await
            .unwrap(),
        Some(())
    );
    assert_eq!(completion.pending_requests(), 1);
    schedule_deferred_idle_queue_kickoff_immediate(shared, provider, channel, "coalesced");
    assert_eq!(completion.pending_requests(), 2);
    first.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(55), entries.recv())
            .await
            .unwrap(),
        Some(())
    );
    assert_eq!(
        completion.pending_requests(),
        1,
        "the second kick is still running"
    );
    second.send(()).unwrap();
    completion
        .processed(0, std::time::Duration::from_secs(55))
        .await;
    assert_eq!(completion.pending_requests(), 0);
    assert_eq!(completion.started_requests(), 2);
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 0);
    assert!(entries.try_recv().is_err());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn last_dispatch_lease_releases_preserved_input_once_during_shutdown() {
    use crate::services::discord::mailbox_take_next_soft_intervention;
    use crate::services::provider::CancelToken;
    use poise::serenity_prelude::{MessageId, UserId};

    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(7_676_208);
    let id = MessageId::new(76_762_080);
    backlog(&shared, &provider, channel, id.get()).await;
    let mailbox = shared.mailbox(channel);
    let taken = mailbox_take_next_soft_intervention(&shared, &provider, channel).await;
    assert_eq!(
        taken.intervention.as_ref().map(|input| input.message_id),
        Some(id)
    );
    let remaining = taken.dispatch_lease.as_ref().unwrap().clone();
    drop(taken);

    let done = cancel_backstop_test_support::KickoffCompletion::install(channel);
    let (started, mut deliveries) = tokio::sync::mpsc::unbounded_channel();
    let (exiting, exit_seen) = tokio::sync::oneshot::channel();
    let (resume, wait_for_resume) = tokio::sync::oneshot::channel();
    let first_kick = Arc::new(std::sync::Mutex::new(Some((exiting, wait_for_resume))));
    let hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |shared, provider, at, _| {
            let started = started.clone();
            let first_kick = first_kick.clone();
            Box::pin(async move {
                if at != channel {
                    return None;
                }
                let mailbox = shared.mailbox(channel);
                let mut delivered = false;
                if !mailbox.has_active_turn().await.unwrap() {
                    let picked =
                        mailbox_take_next_soft_intervention(&shared, &provider, channel).await;
                    if let Some(input) = picked.intervention {
                        assert!(
                            mailbox
                                .try_start_turn(
                                    Arc::new(CancelToken::new()),
                                    UserId::new(7),
                                    input.message_id
                                )
                                .await
                        );
                        started.send(input.message_id).unwrap();
                        delivered = true;
                    }
                }
                let wait = first_kick.lock().unwrap().take();
                if let Some((exiting, resume)) = wait {
                    exiting.send(()).unwrap();
                    resume.await.unwrap();
                }
                Some(IdleQueueKickoffChannelOutcome { started: delivered })
            })
        },
    ));
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "still_held",
    );
    tokio::time::timeout(Duration::from_secs(1), exit_seen)
        .await
        .unwrap()
        .unwrap();
    assert!(deliveries.is_empty(), "a caller still owns the marker");

    drop(remaining);
    let persistence =
        crate::services::discord::queue_dispatch::persistence_context(&shared, &provider, channel);
    let restored = mailbox.snapshot().await;
    assert_eq!(
        restored
            .intervention_queue
            .iter()
            .map(|next| next.message_id)
            .collect::<Vec<_>>(),
        [id]
    );
    resume.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), deliveries.recv())
            .await
            .unwrap(),
        Some(id)
    );
    done.processed(0, Duration::from_secs(1)).await;

    let shutdown = cancel_backstop_test_support::ShutdownRace::install(channel);
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "duplicate",
    );
    assert!(shutdown.wait(Duration::from_secs(1)).await);
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        channel,
        "duplicate",
    );
    shutdown.release();
    done.processed(0, Duration::from_secs(1)).await;
    assert!(deliveries.is_empty());
    assert_eq!(mailbox.snapshot().await.active_user_message_id, Some(id));
    drop(hook);

    let _ = mailbox.finish_turn(persistence).await;
    let legacy = kicks(channel);
    adopt_then_wake(shared, provider, channel, 76_762_081).await;
    expect_grant(
        &mailbox,
        "an adopted channel dispatches only through the owner",
    )
    .await;
    assert_eq!(legacy.0.load(Ordering::SeqCst), 0);
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 1);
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
    sqlx::query(
        "INSERT INTO sessions (session_key, channel_id, provider, status, hosted_execution)
         VALUES ('held-host', $1, 'claude', 'idle', '{\"state\":\"unknown\"}')",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let hub = pg_wakeup::listening_for_tests(&pool).await;
    let (kicks, hook) = kicks(channel);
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
    tokio::time::timeout(Duration::from_secs(5), async {
        while kicks.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a host change wakes the held input");
    drop((hook, hub, shared));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn held_input_wakes_after_its_dropped_lease_failed_to_settle_once() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(7_676_209);
    backlog(&shared, &ProviderKind::Claude, channel, 76_762_090).await;
    let (kicks, _hook) = kicks(channel);
    let take = async || {
        crate::services::discord::mailbox_take_next_soft_intervention(
            &shared,
            &ProviderKind::Claude,
            channel,
        )
        .await
    };
    let done = cancel_backstop_test_support::KickoffCompletion::install(channel);
    crate::services::discord::queue_io::spawn_turn_completion_idle_queue_listener(
        shared.clone(),
        ProviderKind::Claude,
    );
    done.listener_ready(Duration::from_secs(1)).await;
    let taken = take().await;
    assert!(taken.intervention.is_some());
    shared
        .mailbox(channel)
        .age_inbound_waits_for_test(Duration::from_secs(11))
        .await;
    crate::services::turn_orchestrator::test_support::fail_queue_saves(channel, 1);
    drop(taken);
    assert!(
        shared
            .mailbox(channel)
            .snapshot()
            .await
            .intervention_queue
            .is_empty()
    );
    tokio::time::advance(Duration::from_secs(59)).await;
    tokio::task::yield_now().await;
    assert_eq!(kicks.load(Ordering::SeqCst), 0);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(kicks.load(Ordering::SeqCst), 1);
    assert_eq!(
        take()
            .await
            .intervention
            .map(|input| input.message_id.get()),
        Some(76_762_090)
    );
}

#[tokio::test]
async fn dropped_input_is_taken_again_at_once_after_its_marker_removal_failed() {
    use crate::services::discord::queue_dispatch::mailbox_take_next_automatic_intervention;
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(7_676_212);
    backlog(&shared, &provider, channel, 76_762_120).await;
    let (_kicks, _hook) = kicks(channel);
    let taken = mailbox_take_next_automatic_intervention(&shared, &provider, channel).await;
    assert!(taken.intervention.is_some());
    ChannelMailboxRegistry::fail_next_marker_settle(channel);
    drop(taken);
    let again = tokio::time::timeout(
        Duration::from_secs(1),
        mailbox_take_next_automatic_intervention(&shared, &provider, channel),
    )
    .await
    .expect("the selector answers while a stale marker is on disk");
    assert_eq!(
        again.intervention.map(|input| input.message_id.get()),
        Some(76_762_120)
    );
    assert!(
        shared
            .mailbox(channel)
            .snapshot()
            .await
            .intervention_queue
            .is_empty()
    );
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
    let (kicks, hook) = kicks(channel);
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
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        kicks.load(Ordering::SeqCst),
        0,
        "a routine heartbeat releases nothing"
    );
    polled("stale").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while kicks.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a poller that turned fresh again wakes the held input");
    drop((hook, hub, shared));
    pool.close().await;
    db.drop().await;
}
