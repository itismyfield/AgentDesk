use std::path::PathBuf;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::root_test_support::{human, root, run as block_on};
use super::*;
use crate::services::turn_orchestrator::test_support::fail_queue_saves;

const TOKEN: &str = "queued-head";

fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN, None)
}

fn queue_path(channel: ChannelId) -> PathBuf {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    root.join("claude")
        .join(TOKEN)
        .join(format!("{}.json", channel.get()))
}

fn disk(channel: ChannelId) -> serde_json::Value {
    let content = std::fs::read_to_string(queue_path(channel)).unwrap_or_else(|_| "null".into());
    serde_json::from_str(&content).unwrap()
}

fn label(claim: &QueuedHeadClaim) -> &'static str {
    match claim {
        QueuedHeadClaim::Reserved(_) => "reserved",
        QueuedHeadClaim::NotEligible => "not_eligible",
        QueuedHeadClaim::Contended => "contended",
        QueuedHeadClaim::BlockedUnknown => "blocked_unknown",
        QueuedHeadClaim::PersistenceFailed(error) => {
            assert!(!error.is_empty());
            "persistence_failed"
        }
    }
}

async fn reserve(handle: &ChannelMailboxHandle, head: &Intervention) -> HeadTicket {
    match handle
        .claim_queued_head(QueueIdentity::of(head), ctx())
        .await
    {
        QueuedHeadClaim::Reserved(ticket) => ticket,
        other => panic!("claim of {} was {}", head.message_id, label(&other)),
    }
}

async fn settle(
    handle: &ChannelMailboxHandle,
    ticket: HeadTicket,
    outcome: HeadOutcome,
) -> &'static str {
    match handle.settle_queued_head(ticket, outcome, ctx()).await {
        HeadSettle::Committed(_) => "committed",
        HeadSettle::NotCommitted(_ticket, error) => {
            assert!(!error.is_empty());
            "not_committed"
        }
        HeadSettle::Unknown => "unknown",
        HeadSettle::Stale => "stale",
    }
}

/// Claims `head`, marks it possibly sent and records it submitted.
async fn submit(handle: &ChannelMailboxHandle, head: &Intervention) {
    let ticket = reserve(handle, head).await;
    let HeadSettle::Committed(Some(ticket)) = handle
        .settle_queued_head(ticket, HeadOutcome::MayHaveSent, ctx())
        .await
    else {
        panic!("MayHaveSent was not committed");
    };
    assert_eq!(
        settle(handle, ticket, HeadOutcome::Injected).await,
        "committed"
    );
}

async fn queued(handle: &ChannelMailboxHandle) -> Vec<(u64, Vec<u64>, String)> {
    let queue = handle.snapshot().await.intervention_queue;
    let row = |item: &Intervention| {
        let sources = item.source_message_ids.iter().map(|id| id.get()).collect();
        (item.message_id.get(), sources, item.text.clone())
    };
    queue.iter().map(row).collect()
}

async fn taken(handle: &ChannelMailboxHandle) -> Option<u64> {
    let taken = handle.take_next_soft(ctx()).await;
    taken.intervention.map(|item| item.message_id.get())
}

async fn starts(handle: &ChannelMailboxHandle, id: u64, order: TurnAdmissionOrder) -> bool {
    let token = Arc::new(CancelToken::new());
    let kind = ActiveTurnKind::UserOrAgent;
    (handle.try_start_turn_kinded_with_persistence(
        token,
        UserId::new(9),
        MessageId::new(id),
        kind,
        order,
        ctx(),
    ))
    .await
    .started
}

#[test]
fn a_possibly_sent_head_found_by_a_restart_is_unknown_and_never_resubmitted() {
    let root = root();
    block_on(async {
        for (channel, id, may_have_sent) in [(6_813_012, 12, false), (6_813_013, 13, true)] {
            let channel = ChannelId::new(channel);
            let head = human(id, 7, "status?");
            let live = ChannelMailboxRegistry::default();
            let handle = live.handle(channel);
            assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
            let ticket = reserve(&handle, &head).await;
            if !may_have_sent {
                let restart = ChannelMailboxRegistry::default();
                assert_eq!(taken(&restart.handle(channel)).await, Some(id));
                assert!(disk(channel).is_null(), "an unsent head is released");
                continue;
            }
            let marked = handle
                .settle_queued_head(ticket, HeadOutcome::MayHaveSent, ctx())
                .await;
            assert!(matches!(marked, HeadSettle::Committed(Some(_))));
            assert_eq!(disk(channel)["head_injection"]["phase"], "may_have_sent");

            let restart = ChannelMailboxRegistry::default().handle(channel);
            assert!(restart.enqueue(human(14, 8, "next"), ctx()).await.enqueued);
            assert_eq!(disk(channel)["head_injection"]["phase"], "unknown");
            assert_eq!(taken(&restart).await, None);
            let claim = restart
                .claim_queued_head(QueueIdentity::of(&head), ctx())
                .await;
            assert_eq!(label(&claim), "blocked_unknown");
            assert!(!starts(&restart, 15, TurnAdmissionOrder::Immediate).await);
            assert_eq!(ids(queued(&restart).await), [id, 14]);
        }
    });
    drop(root);
}

/// A clear discards a restart-read Unknown head with its queue even when its writes fail twice;
/// a landed clear republishes the submitted sources the snapshot recorded.
#[test]
fn a_clear_discards_an_unknown_head_from_disk_even_when_its_writes_fail() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_995_001);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let done = human(30, 6, "done");
        assert!(handle.enqueue(done.clone(), ctx()).await.enqueued);
        submit(&handle, &done).await;
        let head = human(31, 7, "status?");
        assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
        let ticket = reserve(&handle, &head).await;
        let settled = settle(&handle, ticket, HeadOutcome::Unconfirmed).await;
        assert_eq!(settled, "unknown");
        assert!(handle.enqueue(human(32, 8, "b"), ctx()).await.enqueued);
        assert!(handle.enqueue(human(33, 9, "c"), ctx()).await.enqueued);

        let restart = ChannelMailboxRegistry::default().handle(channel);
        let hydrated = restart.hydrate_pending_queue_from_disk(ctx()).await;
        assert_eq!(hydrated.persistence_error, None);
        assert_eq!(ids(queued(&restart).await), [31, 32, 33]);
        assert_eq!(disk(channel)["head_injection"]["phase"], "unknown");
        let before = std::fs::read(queue_path(channel)).unwrap();
        ChannelMailboxRegistry::fail_clear_removals(channel, false, 2, false);
        fail_queue_saves(channel, 2);
        let failed = restart.clear(ctx()).await;
        assert_eq!(failed.persistence.failed, ["queue_unlink", "queue_publish"]);
        let kinds: Vec<_> = failed.queue_exit_events.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [QueueExitKind::Superseded; 3]);
        for id in [31, 32, 33] {
            assert!(failed.discarded_message_ids.contains(&MessageId::new(id)));
        }
        assert!(queued(&restart).await.is_empty());
        assert_eq!(std::fs::read(queue_path(channel)).unwrap(), before);
        assert!(restart.enqueue(human(34, 8, "next"), ctx()).await.enqueued);
        assert_eq!(
            taken(&restart).await,
            Some(34),
            "the head left on disk holds nothing"
        );

        let cleared = restart.clear(ctx()).await;
        assert_eq!(
            (cleared.persistence.retried, cleared.persistence.failed),
            Default::default()
        );
        assert!(queued(&restart).await.is_empty());
        let written = disk(channel);
        assert_eq!(written["items"], serde_json::json!([]));
        assert!(written["head_injection"].is_null());
        assert_eq!(written["terminal_identities"][0]["primary"], 30);
        assert!(restart.enqueue(human(35, 8, "later"), ctx()).await.enqueued);
        assert_eq!(taken(&restart).await, Some(35));
    });
}

fn ids(rows: Vec<(u64, Vec<u64>, String)>) -> Vec<u64> {
    rows.iter().map(|row| row.0).collect()
}

async fn restarted(channel: ChannelId) -> Vec<u64> {
    let fresh = ChannelMailboxRegistry::default().handle(channel);
    let hydrated = fresh.hydrate_pending_queue_from_disk(ctx()).await;
    assert_eq!(hydrated.persistence_error, None);
    ids(queued(&fresh).await)
}

#[path = "queued_head_prefix_tests.rs"]
mod prefix;

#[path = "clear_trust_tests.rs"]
mod clear_trust;

/// Only a pending queue file that cannot be read or parsed is marked unread; a namespace the
/// actor already holds a head for refuses another namespace's merge with a plain error.
#[test]
fn a_namespace_conflict_is_not_a_queue_read_failure() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_709_901);
        let head = human(6_709_911, 7, "head");
        let handle = ChannelMailboxRegistry::default().handle(channel);
        assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
        let _ticket = reserve(&handle, &head).await;
        let other = QueuePersistenceContext::new(&ProviderKind::Claude, "other-namespace", None);
        let merged = handle
            .merge_restored_queue_items(vec![human(6_709_912, 7, "restored")], other)
            .await;
        let error = merged
            .persistence_error
            .expect("the other namespace is refused");
        assert!(error.contains("another token namespace"), "{error}");
        assert!(!crate::services::turn_orchestrator::is_queue_unread(&error));
    });
}

#[test]
fn agy_queue_settles_before_the_unreserved_next_turn_starts_once_across_restart() {
    use crate::services::tui_o::store::agy_delivery::QueueEvidence;

    let _root = root();
    block_on(async {
        for restart in [false, true] {
            let channel = ChannelId::new(if restart { 8_339_304 } else { 8_339_303 });
            let context = QueuePersistenceContext::new(&ProviderKind::Antigravity, TOKEN, None);
            let live = ChannelMailboxRegistry::default().handle(channel);
            let start = async |handle: &ChannelMailboxHandle, id| {
                handle
                    .try_start_turn_kinded_with_persistence(
                        Arc::new(CancelToken::new()),
                        UserId::new(7),
                        MessageId::new(id),
                        ActiveTurnKind::UserOrAgent,
                        TurnAdmissionOrder::BehindQueue,
                        context.clone(),
                    )
                    .await
                    .started
            };
            let handed_off = async |handle: &ChannelMailboxHandle| {
                matches!(
                    handle.agy_queue_evidence(context.clone()).await,
                    Ok(QueueEvidence::DurableHandoff)
                )
            };
            assert!(start(&live, 303).await);
            let t4 = human(304, 7, "t4");
            assert!(live.enqueue(t4, context.clone()).await.enqueued);
            assert!(live.finish_turn(context.clone()).await.has_pending);
            assert!(live.snapshot().await.pending_user_dispatch.is_none());
            assert!(handed_off(&live).await);
            assert_eq!(ids(queued(&live).await), [304]);
            let restored = if restart {
                drop(live);
                let fresh = ChannelMailboxRegistry::default().handle(channel);
                assert!(fresh.agy_queue_evidence(context.clone()).await.is_err());
                let hydrated = fresh.hydrate_pending_queue_from_disk(context.clone()).await;
                assert!(hydrated.persistence_error.is_none());
                assert_eq!(hydrated.absorbed, 1);
                fresh
            } else {
                live
            };
            assert!(handed_off(&restored).await);
            let take = restored.take_next_soft(context.clone()).await;
            let head = take.intervention.unwrap();
            assert_eq!(head.message_id.get(), 304);
            assert_eq!(head.text, "t4");
            assert!(take.dispatch_lease.is_some());
            assert!(handed_off(&restored).await);
            assert!(start(&restored, head.message_id.get()).await);
            assert!(!start(&restored, head.message_id.get()).await);
            assert!(matches!(
                restored.agy_queue_evidence(context.clone()).await,
                Ok(QueueEvidence::CheckedEmpty)
            ));
            assert!(!restored.finish_turn(context.clone()).await.has_pending);
            let again = ChannelMailboxRegistry::default().handle(channel);
            let empty = again.take_next_soft(context).await;
            assert!(empty.persistence_error.is_none());
            assert!(empty.intervention.is_none());
        }
    });
}

#[test]
fn agy_queue_never_confirms_a_memory_only_or_different_persisted_head() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(8_339_305);
        let provider = ProviderKind::Antigravity;
        let context = QueuePersistenceContext::new(&provider, TOKEN, None);
        let handle = ChannelMailboxRegistry::default().handle(channel);
        let mut regenerated = human(305, 7, "original");
        let admission = handle.enqueue(regenerated.clone(), context.clone()).await;
        assert!(admission.enqueued);
        regenerated.source_message_queued_generations[0].queued_generation += 1;
        for disk in [
            vec![],
            vec![human(305, 7, "different")],
            vec![human(306, 7, "original")],
            vec![regenerated],
        ] {
            save_channel_queue(&provider, TOKEN, channel, &disk, None).unwrap();
            assert!(handle.agy_queue_evidence(context.clone()).await.is_err());
        }
        assert_eq!(ids(queued(&handle).await), [305]);
    });
}
