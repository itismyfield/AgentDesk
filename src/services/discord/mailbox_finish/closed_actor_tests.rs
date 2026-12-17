//! Wrappers whose request reached a purge-closed actor: automatic follow-up stops there, and
//! accepted work handed back to the channel lands on the successor or is reported unrestored.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::FutureExt;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use crate::services::discord::health::test_support::{FollowUp, isolated_runtime_root, queued};
use crate::services::discord::{self as discord, SharedData};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::registry_purge::MailboxPurgeOutcome;
use crate::services::turn_orchestrator::{
    RecoveryDoneSignal, load_channel_pending_dispatch_marker, load_channel_pending_queue_for_tests,
    save_channel_pending_dispatch_marker, save_channel_queue,
};

const QUEUED: u64 = 21;
const OFFERED: u64 = 22;

fn latched(signal: &RecoveryDoneSignal) -> bool {
    signal.wait().now_or_never().is_some()
}

async fn queued_behind_purge<'a, T>(
    shared: &SharedData,
    channel: ChannelId,
    wrapper: impl Future<Output = T> + 'a,
) -> Pin<Box<dyn Future<Output = T> + 'a>> {
    let purge = shared.mailboxes.remove_idle_entry(channel);
    tokio::pin!(purge);
    assert!(futures::poll!(purge.as_mut()).is_pending());
    let mut wrapper: Pin<Box<dyn Future<Output = T> + 'a>> = Box::pin(wrapper);
    assert!(futures::poll!(wrapper.as_mut()).is_pending());
    assert_eq!(purge.await, MailboxPurgeOutcome::Removed);
    wrapper
}

/// T-E3w — a wrapper whose request the closed actor refused runs no follow-up,
/// not even the `recovery_done` mark of the actor that refused it.
#[tokio::test]
async fn refused_wrapper_request_runs_no_follow_up() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let mut followed_up = Vec::new();
    for (index, case) in FollowUp::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(5_951_601 + index as u64);
        let old = shared.mailbox(channel);
        let message = MessageId::new(QUEUED);
        let request = case.run(&shared, &provider, channel, message, None);
        let wrapper = queued_behind_purge(&shared, channel, request).await;
        let successor = shared.mailbox(channel);
        let kickoff = successor
            .recovery_kickoff(Arc::new(CancelToken::new()), UserId::new(1), None)
            .await;
        assert!(kickoff.activated_turn(), "{case:?}: {kickoff:?}");
        wrapper.await;
        let recovering = successor.snapshot().await.recovery_started_at.is_some();
        if latched(old.recovery_done()) || latched(successor.recovery_done()) || !recovering {
            followed_up.push(case);
        }
        discord::mailbox_finish_turn(&shared, &provider, channel).await;
    }
    assert!(
        followed_up.is_empty(),
        "a refused request still ran wrapper follow-up: {followed_up:?}"
    );
}

async fn start_test_turn(
    shared: &SharedData,
    channel: ChannelId,
    message: MessageId,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    assert!(
        discord::mailbox_try_start_turn(shared, channel, token.clone(), UserId::new(1), message)
            .await
    );
    token
}

#[tokio::test]
async fn accepted_wrapper_follow_up_never_latches_a_successor_recovery() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let mut latched_successors = Vec::new();
    for (index, case) in FollowUp::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(5_951_701 + index as u64);
        let message = MessageId::new(5_951_801 + index as u64);
        let old = shared.mailbox(channel);
        let mut nonce = None;
        if case.needs_live_turn() {
            let token = start_test_turn(&shared, channel, message).await;
            token
                .cancelled
                .store(matches!(case, FollowUp::FinishCancelled), Ordering::Relaxed);
            nonce = token.turn_nonce().map(str::to_owned);
        }

        let mut wrapper = case.run(&shared, &provider, channel, message, nonce);
        assert!(
            futures::poll!(wrapper.as_mut()).is_pending(),
            "{case:?}: the request is queued on the old actor"
        );
        assert_eq!(
            shared.mailboxes.remove_idle_entry(channel).await,
            MailboxPurgeOutcome::Removed,
            "{case:?}: the old actor answered first, then was idle and purged"
        );
        assert!(old.snapshot().await.cancel_token.is_none());

        let successor_signal = shared.mailboxes.recovery_done(channel);
        let kickoff = shared
            .mailbox(channel)
            .recovery_kickoff(
                Arc::new(CancelToken::new()),
                UserId::new(1),
                Some(MessageId::new(5_951_901 + index as u64)),
            )
            .await;
        assert!(kickoff.activated_turn(), "{case:?}: {kickoff:?}");
        assert!(!latched(&successor_signal));

        wrapper.await;
        assert!(
            latched(old.recovery_done()),
            "{case:?}: the accepting actor's own signal is marked"
        );
        let successor = shared.mailbox(channel).snapshot().await;
        assert!(
            successor.recovery_started_at.is_some(),
            "{case:?}: the successor's recovery is still in progress"
        );
        let global =
            crate::services::turn_orchestrator::ChannelMailboxRegistry::global_recovery_done(
                channel,
            );
        if latched(&successor_signal) || global.as_deref().is_some_and(latched) {
            latched_successors.push(case);
        }
        discord::mailbox_finish_turn(&shared, &provider, channel).await;
    }
    assert!(
        latched_successors.is_empty(),
        "an accepted old-actor follow-up latched the successor's recovery_done: \
         {latched_successors:?}"
    );
}

#[tokio::test]
async fn force_purge_finish_never_reaches_a_successor_actor() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let registry = discord::health::HealthRegistry::new();
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    let registry = Arc::new(registry);
    let channel = ChannelId::new(5_951_721);
    let old = shared.mailbox(channel);
    let killed = start_test_turn(&shared, channel, MessageId::new(5_951_821)).await;
    killed.cancelled.store(true, Ordering::Relaxed);

    let target = crate::services::turn_lifecycle::TurnLifecycleTarget {
        provider: Some(provider.clone()),
        channel_id: Some(channel),
        tmux_name: String::new(),
    };
    let purge = crate::services::queue::force_purge_channel_mailbox(Some(&registry), &target, None);
    tokio::pin!(purge);
    let mut accepted = false;
    for _ in 0..8 {
        assert!(futures::poll!(purge.as_mut()).is_pending());
        if old.snapshot().await.cancel_token.is_none() {
            accepted = true;
            break;
        }
    }
    assert!(
        accepted,
        "the old actor accepted the purge and released the killed anchor"
    );
    assert_eq!(
        shared.mailboxes.remove_idle_entry(channel).await,
        MailboxPurgeOutcome::Removed
    );
    let successor_turn = start_test_turn(&shared, channel, MessageId::new(5_951_822)).await;
    successor_turn.cancelled.store(true, Ordering::Relaxed);

    assert_eq!(purge.await.map(|counts| counts.drained), Some(0));
    let live = shared.mailbox(channel).snapshot().await.cancel_token;
    assert!(
        live.is_some_and(|token| Arc::ptr_eq(&token, &successor_turn)),
        "the post-purge finish released the successor's turn"
    );
    discord::mailbox_finish_cancelled_turn(&shared, channel).await;
}

#[tokio::test]
async fn cancelled_finish_is_bound_to_the_expected_actor() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let registry = discord::health::HealthRegistry::new();
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    let channel = ChannelId::new(5_951_722);
    let purged = shared.mailbox(channel);
    assert_eq!(
        shared.mailboxes.remove_idle_entry(channel).await,
        MailboxPurgeOutcome::Removed
    );
    let live = shared.mailbox(channel);
    let token = start_test_turn(&shared, channel, MessageId::new(5_951_823)).await;
    token.cancelled.store(true, Ordering::Relaxed);

    let skipped = discord::health::finish_cancelled_provider_channel_mailbox(
        Some(&registry),
        Some(provider.as_str()),
        Some(channel.get()),
        "incarnation_bound_finish_test",
        Some(&purged),
    )
    .await;
    assert!(!skipped.cleared_active_turn);
    assert!(live.snapshot().await.cancel_token.is_some());

    let finished = discord::health::finish_cancelled_provider_channel_mailbox(
        Some(&registry),
        Some(provider.as_str()),
        Some(channel.get()),
        "incarnation_bound_finish_test",
        Some(&live),
    )
    .await;
    assert!(finished.cleared_active_turn);
    assert!(live.snapshot().await.cancel_token.is_none());
}

#[tokio::test]
async fn a_foreign_actor_spawn_never_hides_the_recovery_done_wake() {
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let channel = ChannelId::new(5_951_731);
    let _earlier = ChannelMailboxRegistry::default().handle(channel);
    let kickoff = shared
        .mailbox(channel)
        .recovery_kickoff(Arc::new(CancelToken::new()), UserId::new(1), None)
        .await;
    assert!(kickoff.activated_turn(), "{kickoff:?}");

    let _foreign = ChannelMailboxRegistry::default().handle(channel);
    let watched = ChannelMailboxRegistry::global_recovery_done(channel)
        .expect("the recovering actor published its signal");
    discord::mailbox_finish_turn(&shared, &provider, channel).await;
    assert!(
        latched(&watched),
        "the watcher waits on the foreign actor's signal and misses the wake"
    );
}

#[derive(Clone, Copy, Debug)]
enum Restitution {
    RequeueFront,
    MergeQueueItems,
    Hydrate,
}

impl Restitution {
    async fn run(self, shared: &SharedData, provider: &ProviderKind, channel: ChannelId) {
        let offered = queued(OFFERED);
        match self {
            Self::RequeueFront => drop(
                discord::mailbox_requeue_intervention_front(shared, provider, channel, offered)
                    .await,
            ),
            Self::MergeQueueItems => {
                let items = vec![offered];
                let merge =
                    discord::mailbox_merge_restored_queue_items(shared, provider, channel, items);
                drop(merge.await)
            }
            Self::Hydrate => drop(
                discord::mailbox_hydrate_pending_queue_from_disk(shared, provider, channel).await,
            ),
        }
    }
}

#[tokio::test]
async fn restitution_during_purge_lands_on_the_successor() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let ids = |queue: &[crate::services::turn_orchestrator::Intervention]| -> Vec<u64> {
        queue.iter().map(|item| item.message_id.get()).collect()
    };
    let mut lost = Vec::new();
    for (index, row) in [
        Restitution::RequeueFront,
        Restitution::MergeQueueItems,
        Restitution::Hydrate,
    ]
    .into_iter()
    .enumerate()
    {
        let channel = ChannelId::new(5_951_611 + index as u64);
        let old = shared.mailbox(channel);
        let request = row.run(&shared, &provider, channel);
        let wrapper = queued_behind_purge(&shared, channel, request).await;
        let persistence = discord::queue_persistence_context(&shared, &provider, channel);
        let successor = shared.mailbox(channel);
        assert!(
            successor
                .enqueue(queued(QUEUED), persistence)
                .await
                .enqueued
        );
        // A merged item is merged only while the file still holds it.
        if matches!(row, Restitution::Hydrate | Restitution::MergeQueueItems) {
            let disk = [queued(QUEUED), queued(OFFERED)];
            save_channel_queue(&provider, &shared.token_hash, channel, &disk, None).unwrap();
        }
        wrapper.await;
        let memory = ids(&successor.snapshot().await.intervention_queue);
        let token_hash = &shared.token_hash;
        let disk = ids(&load_channel_pending_queue_for_tests(&provider, token_hash, channel).0);
        let closed_took_work = !old.snapshot().await.intervention_queue.is_empty();
        if !memory.contains(&OFFERED) || memory != disk || closed_took_work {
            lost.push(format!(
                "{row:?}: memory={memory:?} disk={disk:?} closed={closed_took_work}"
            ));
        }
        discord::mailbox_clear_channel(&shared, &provider, channel).await;
    }
    assert!(
        lost.is_empty(),
        "restitution missed the successor:\n{}",
        lost.join("\n")
    );
}

/// A successor's soft take, restart drain and front requeue keep a queue left only on disk,
/// not rewrite it away.
#[tokio::test]
async fn whole_queue_writes_keep_a_disk_only_queue() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let token_hash = &shared.token_hash;
    for (index, arm) in ["take", "drain", "requeue"].into_iter().enumerate() {
        let channel = ChannelId::new(5_951_651 + index as u64);
        save_channel_queue(&provider, token_hash, channel, &[queued(OFFERED)], None).unwrap();
        let persistence = discord::queue_persistence_context(&shared, &provider, channel);
        let mailbox = shared.mailbox(channel);
        if arm == "take" {
            let taken = mailbox.take_next_soft(persistence).await.intervention;
            assert_eq!(taken.map(|item| item.message_id.get()), Some(OFFERED));
            continue;
        }
        let expected: &[u64] = if arm == "drain" {
            mailbox.restart_drain(persistence).await;
            &[OFFERED]
        } else {
            assert!(
                mailbox
                    .requeue_front(queued(QUEUED), persistence)
                    .await
                    .enqueued
            );
            &[QUEUED, OFFERED]
        };
        let disk = load_channel_pending_queue_for_tests(&provider, token_hash, channel).0;
        let ids: Vec<u64> = disk.iter().map(|item| item.message_id.get()).collect();
        assert_eq!(ids, expected, "{arm}");
    }
}

/// A queue file that exists but cannot be read (broken JSON, bytes that are not UTF-8) stops the
/// marker restore, take, drain and requeue with an error, leaving file and memory as they were.
#[tokio::test]
async fn unreadable_disk_queue_stops_whole_queue_writes() {
    let _root = isolated_runtime_root();
    let shared = discord::make_shared_data_for_tests();
    let arms = ["marker", "take", "drain", "requeue"];
    let rows = arms
        .into_iter()
        .flat_map(|arm| [(arm, "json"), (arm, "utf8")]);
    let mut broken = Vec::new();
    for (index, (arm, fault)) in rows.enumerate() {
        let channel = ChannelId::new(5_951_661 + index as u64);
        if let Err(why) = unreadable_queue_row(&shared, channel, arm, fault).await {
            broken.push(format!("{arm}/{fault}: {why}"));
        }
    }
    assert!(broken.is_empty(), "{broken:#?}");
}

async fn unreadable_queue_row(
    shared: &SharedData,
    channel: ChannelId,
    arm: &str,
    fault: &str,
) -> Result<(), String> {
    let (provider, token_hash) = (ProviderKind::Claude, &shared.token_hash);
    save_channel_queue(&provider, token_hash, channel, &[queued(OFFERED)], None).unwrap();
    let dir = discord::runtime_store::discord_pending_queue_root().unwrap();
    let path = dir
        .join(provider.as_str())
        .join(token_hash)
        .join(format!("{}.json", channel.get()));
    let before: &[u8] = if fault == "json" {
        b"[{broken"
    } else {
        b"[\xff]"
    };
    std::fs::write(&path, before).unwrap();
    let persistence = discord::queue_persistence_context(shared, &provider, channel);
    let mailbox = shared.mailbox(channel);
    let (error, handed_out) = match arm {
        "marker" => {
            let marker = queued(QUEUED);
            save_channel_pending_dispatch_marker(&provider, token_hash, channel, &marker, None)
                .unwrap();
            let restored = mailbox
                .merge_restored_dispatch_marker(marker, None, persistence)
                .await;
            let kept = load_channel_pending_dispatch_marker(&provider, token_hash, channel);
            (restored.persistence_error, kept.is_none())
        }
        "take" => {
            let taken = mailbox.take_next_soft(persistence).await;
            let handed_out = taken.intervention.is_some() || taken.dispatch_lease.is_some();
            (taken.persistence_error, handed_out)
        }
        "drain" => (
            mailbox.restart_drain(persistence).await.persistence_error,
            false,
        ),
        _ => {
            let requeued = mailbox.requeue_front(queued(QUEUED), persistence).await;
            (requeued.persistence_error, requeued.enqueued)
        }
    };
    let memory = mailbox.snapshot().await.intervention_queue.len();
    let after = std::fs::read(&path).map_err(|error| error.kind().to_string());
    match (error, handed_out, memory, after) {
        (Some(_), false, 0, Ok(after)) if after == before => Ok(()),
        (error, handed_out, memory, after) => Err(format!(
            "error {error:?}, dispatched/enqueued/marker spent {handed_out}, memory {memory}, \
             file {:?}",
            after.map(|after| after == before)
        )),
    }
}

/// T-E3t — a soft-queue take the closed actor refused says nothing about the
/// queue, so it must not spend the channel's pending catch-up retry.
#[tokio::test]
async fn refused_take_keeps_the_pending_catch_up_retry() {
    let _root = isolated_runtime_root();
    let provider = ProviderKind::Claude;
    let shared = discord::make_shared_data_for_tests();
    let _ = shared
        .http
        .cached_bot_token
        .set("Bot test-token".to_string());
    let channel = ChannelId::new(5_951_631);
    discord::catch_up::retry_state::arm_catch_up_retry_for_tests(&shared, channel, 1);
    let _old = shared.mailbox(channel);
    let take =
        discord::queue_dispatch::mailbox_take_next_soft_intervention(&shared, &provider, channel);
    let wrapper = queued_behind_purge(&shared, channel, take).await;
    assert!(wrapper.await.intervention.is_none());
    assert!(
        shared.catch_up_retry_pending.contains_key(&channel),
        "the refused take consumed the channel's pending catch-up retry"
    );
}
