use crate::services::discord::queue_io::{
    schedule_deferred_idle_queue_kickoff, schedule_deferred_idle_queue_kickoff_immediate,
};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::services::discord::queue_io::cancel_backstop_test_support;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::{IdleQueueKickoffChannelOutcome, SharedData};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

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
async fn granted(mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle) -> bool {
    let read = mailbox.v2_request(|slot| {
        Ok(slot
            .as_ref()
            .is_some_and(|owner| owner.last_grant_number_for_test() != 0))
    });
    read.await.unwrap()
}

async fn expect_grant(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    what: &str,
) {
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

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn no_backstop_schedules_or_fires_a_kick_at_an_owned_queue() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (owned, plain) = (ChannelId::new(7_676_201), ChannelId::new(7_676_202));
    let provider = ProviderKind::Claude;
    let completion = cancel_backstop_test_support::KickoffCompletion::install(owned);
    let (owned_kicks, hook) = kicks(owned);
    let mailbox = shared.mailbox(owned);
    let dir = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let file = dir.join("claude/owned-backstop/7676201.json");
    mailbox
        .v2_adopt(file, "owned-backstop".into())
        .await
        .unwrap();
    let original: crate::services::turn_orchestrator::PendingQueueItem =
        serde_json::from_value(serde_json::json!({"author_id":7,"message_id":76_762_011,
            "channel_id":owned.get(),"source_message_ids":[76_762_011],"queued_generation":1,
            "text":"owned front"}))
        .unwrap();
    let admitted = admit(&mailbox, &original, AdmissionTicket::new()).await;
    assert!(matches!(
        admitted,
        crate::services::discord::queue_io::input_owner::admission::Admission::Accepted(_)
    ));
    schedule_deferred_idle_queue_kickoff_immediate(
        shared.clone(),
        provider.clone(),
        owned,
        "owned",
    );
    completion
        .processed(0, std::time::Duration::from_secs(55))
        .await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    expect_grant(&mailbox, "a schedule is one direct owner wake").await;
    let wakes = cancel_backstop_test_support::owner_wakes(owned);
    assert_eq!(wakes, 1, "one wake for the completion event");
    for at in [5, 30, 60] {
        tokio::time::sleep(std::time::Duration::from_secs(at)).await;
        assert_eq!(owned_kicks.load(Ordering::SeqCst), 0, "{at}s");
    }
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
    let persistence = crate::services::discord::queue_dispatch::persistence_context;
    let queued =
        crate::services::turn_orchestrator::ChannelMailboxRegistry::queued_for_test(76_762_040);
    let context = persistence(&shared, &provider, channel);
    shared
        .mailbox(channel)
        .replace_queue(vec![queued], context)
        .await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let hook = Arc::new(move |shared: Arc<SharedData>, provider, at, _| {
        let seen = seen.clone();
        Box::pin(async move {
            if at != channel {
                return None;
            }
            seen.fetch_add(1, Ordering::SeqCst);
            let mailbox = shared.mailbox(at);
            mailbox
                .replace_queue(Vec::new(), persistence(&shared, &provider, at))
                .await;
            let dir = crate::services::discord::runtime_store::discord_pending_queue_root();
            let file = dir.unwrap().join("claude/owned-backstop/7676204.json");
            mailbox
                .v2_ensure(file, "owned-backstop".into())
                .await
                .unwrap();
            let original: crate::services::turn_orchestrator::PendingQueueItem =
                serde_json::from_value(serde_json::json!({"author_id":7,"message_id":76_762_041,
                    "channel_id":at.get(),"source_message_ids":[76_762_041],
                    "queued_generation":1,"text":"owned front"}))
                .unwrap();
            let _ = admit(&mailbox, &original, AdmissionTicket::new()).await;
            schedule_deferred_idle_queue_kickoff(shared.clone(), provider, at, "after_owner");
            Some(IdleQueueKickoffChannelOutcome::default())
        }) as std::pin::Pin<Box<dyn std::future::Future<Output = _> + Send>>
    });
    let _hook = crate::services::discord::queue_io::set_idle_queue_kick_hook_for_tests(hook);
    schedule_deferred_idle_queue_kickoff_immediate(shared.clone(), provider, channel, "first");
    completion
        .processed(0, std::time::Duration::from_secs(55))
        .await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the initial legacy kick ran once"
    );
    let mailbox = shared.mailbox(channel);
    expect_grant(&mailbox, "the coalesced schedule woke the owner").await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 1);
}

/// Finishing the first kick cannot acknowledge a request that arrived during that kick.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_coalesced_request_is_acknowledged_only_after_its_own_evaluation() {
    let _root = crate::services::discord::health::test_support::isolated_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let channel = ChannelId::new(7_676_206);
    let provider = ProviderKind::Claude;
    let waiting =
        crate::services::turn_orchestrator::ChannelMailboxRegistry::queued_for_test(76_762_060);
    let context =
        crate::services::discord::queue_dispatch::persistence_context(&shared, &provider, channel);
    shared
        .mailbox(channel)
        .replace_queue(vec![waiting], context)
        .await;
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
}
