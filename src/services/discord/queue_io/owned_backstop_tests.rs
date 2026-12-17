//! An input owner's queue is woken by its own events: no backstop timer schedules or fires a kick
//! for it, while an unowned channel's backstop still kicks.
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::services::discord::queue_io::backstop_hooks_for_tests::{
    OwnerAnsweredHook, request_unobserved, set_owner_answered_hook,
};
use crate::services::discord::queue_io::cancel_backstop_test_support;
use crate::services::discord::queue_io::input_owner::admission::{AdmissionTicket, admit};
use crate::services::discord::queue_io::{
    DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY, arm_event_backstop_after_no_start_if_queue_nonempty,
    arm_slow_idle_queue_backstop_if_queue_nonempty, schedule_deferred_idle_queue_kickoff,
    schedule_deferred_idle_queue_kickoff_immediate,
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

async fn slow_owner_handoff(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    completion: &cancel_backstop_test_support::KickoffCompletion,
) {
    let outcome = IdleQueueKickoffChannelOutcome::default();
    assert!(
        arm_event_backstop_after_no_start_if_queue_nonempty(
            shared, provider, channel, outcome, "slow",
        )
        .await,
        "the unowned backlog arms the slow cycle"
    );
    tokio::time::sleep(DEFERRED_IDLE_QUEUE_BACKSTOP_DELAY + Duration::from_secs(1)).await;
    completion.backstop_cycles(1, Duration::from_secs(55)).await;
    completion.processed(0, Duration::from_secs(55)).await;
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// An early deferred kick fires nothing at an owned queue, a later schedule is one owner wake, and
/// for 3 to 60 seconds no backstop kicks it, while an unowned channel's schedule still kicks.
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
    assert!(!granted(&mailbox).await, "nor woke the owner");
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
    assert_eq!(wakes, 1, "and only one actual owner wake");
    assert!(!arm_slow_idle_queue_backstop_if_queue_nonempty(&shared, &provider, owned, "o").await);
    let outcome = IdleQueueKickoffChannelOutcome::default();
    let armed = arm_event_backstop_after_no_start_if_queue_nonempty(
        &shared, &provider, owned, outcome, "o",
    );
    assert!(!armed.await);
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

/// While the slow cycle's kick runs, V1 drains, the owner takes the channel and a new event's
/// schedule coalesces into the cycle's slot: once that cycle ends, the schedule is the owner's wake.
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
    slow_owner_handoff(&shared, &provider, channel, &completion).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the slow cycle kicked once"
    );
    let mailbox = shared.mailbox(channel);
    expect_grant(&mailbox, "the coalesced schedule woke the owner").await;
    assert_eq!(cancel_backstop_test_support::owner_wakes(channel), 1);
}

/// A schedule coalesced after the slow cycle's owner check answered "not owned", as the owner
/// took the channel, wakes that owner exactly once.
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
    slow_owner_handoff(&shared, &provider, channel, &completion).await;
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
    joined_requests(ChannelId::new(7_676_206), false).await;
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn an_unobserved_request_joins_the_next_evaluation_without_an_ack() {
    joined_requests(ChannelId::new(7_676_207), true).await;
}

async fn joined_requests(channel: ChannelId, unobserved: bool) {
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
    if unobserved {
        request_unobserved(&shared, channel);
        assert_eq!(completion.pending_requests(), 1);
    }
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
