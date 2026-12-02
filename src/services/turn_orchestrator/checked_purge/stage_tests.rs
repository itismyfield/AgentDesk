//! The checked purge at its actor: wherever it stops, the actor's queue, the queue file, the
//! dispatch marker and the receipt agree, and a queue that changed after the capture is refused.

use super::super::pending_queue_persistence::load_channel_pending_queue;
use super::super::test_support::{AGENTDESK_ROOT_DIR_ENV, lock_test_env};
use super::herdr::{CheckedPurge, PurgeStage};
use super::*;
use crate::services::cluster::attachment_transfer::uploads::Upload;

const TOKEN: &str = "checked-purge";
const GENERATION: u64 = 5;

/// Where each row stops; the queue, receipt, file and marker it leaves are asserted per row.
const STAGES: [&str; 10] = [
    "saved",
    "reservation-kept",
    "not-saved",
    "published-error",
    "dir-sync-failed",
    "marker-failed",
    "foreign-namespace",
    "file-differs",
    "reserved-head",
    "closed",
];

/// Changes to the captured queue, each made after the capture and before the purge.
const CHANGES: [&str; 12] = [
    "unchanged",
    "text",
    "author",
    "reply-boundary",
    "reply-context",
    "source-ids",
    "source-generation",
    "segments",
    "uploads",
    "route",
    "order",
    "reservation",
];

/// The actor's queue and reservation, then the queue file and dispatch marker of `TOKEN`.
type Held = (Vec<u64>, Option<u64>, Vec<u64>, Option<u64>);

fn ctx(token: &str) -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, token, None)
}

fn human(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: GENERATION,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration::user_instruction(
            MessageId::new(id),
            GENERATION,
        )],
        source_text_segments: Vec::new(),
        text: text.into(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

fn ids(items: &[Intervention]) -> Vec<u64> {
    items.iter().map(|item| item.message_id.get()).collect()
}

async fn held(handle: &ChannelMailboxHandle, channel: ChannelId) -> Held {
    let snapshot = handle.snapshot().await;
    let (file, _) = load_channel_pending_queue(&ProviderKind::Claude, TOKEN, channel);
    let marker = load_channel_pending_dispatch_marker(&ProviderKind::Claude, TOKEN, channel);
    let reserved = snapshot.pending_user_dispatch.map(MessageId::get);
    let marker = marker.map(|(item, _)| item.message_id.get());
    (
        ids(&snapshot.intervention_queue),
        reserved,
        ids(&file),
        marker,
    )
}

async fn expected(handle: &ChannelMailboxHandle) -> ExpectedQueue {
    ExpectedQueue::of(&handle.try_snapshot().await.unwrap())
}

async fn purge(
    handle: &ChannelMailboxHandle,
    token: &str,
    expected: ExpectedQueue,
) -> CheckedPurge {
    let purge = handle.try_purge_queue_if_unchanged(ctx(token), expected);
    purge.await.unwrap()
}

/// The stage a purge stopped at and the ids it reports removed.
fn outcome(purge: &CheckedPurge) -> (Option<PurgeStage>, Vec<u64>) {
    let stage = purge.failed.as_ref().map(|(stage, _)| *stage);
    (stage, ids(&purge.receipt))
}

/// Runs `work` on a current-thread runtime under a fresh runtime root.
fn rooted(work: impl std::future::Future<Output = ()>) {
    let _lock = lock_test_env();
    let root = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, root.path()) };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work);
    unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
}

/// `row`'s change to the captured queue `[61, 62]`.
fn change(row: &str, queue: &mut Vec<Intervention>) {
    let first = &mut queue[0];
    match row {
        "text" => first.text.push('!'),
        "author" => first.author_id = UserId::new(8),
        "reply-boundary" => first.has_reply_boundary = true,
        "reply-context" => first.reply_context = Some("quoted".into()),
        "source-ids" => first.source_message_ids.push(MessageId::new(60)),
        "source-generation" => first.source_message_queued_generations[0].queued_generation += 1,
        "segments" => {
            first.source_message_ids.push(MessageId::new(60));
            first.source_text_segments = vec![
                SourceMessageTextSegment::new(MessageId::new(61), "first"),
                SourceMessageTextSegment::new(MessageId::new(60), "absorbed"),
            ];
        }
        "uploads" => first.pending_uploads = vec![Upload::Local("late".into())],
        "route" => {
            let route = QueuedRoute {
                target: ChannelId::new(9),
                parent: None,
                role: None,
            };
            *first = first.clone().with_route(route);
        }
        "order" => queue.swap(0, 1),
        _ => unreachable!("unknown change {row}"),
    }
}

// The purge compares every persisted field of every item, their order and the reservation: any
// change after the capture refuses it and leaves the changed queue in memory and in its file.
#[test]
fn checked_purge_refuses_any_change_after_the_capture() {
    rooted(async {
        let mut rows = 0;
        for (index, row) in CHANGES.into_iter().enumerate() {
            let channel = ChannelId::new(6_772_401 + index as u64);
            let registry = ChannelMailboxRegistry::default();
            let handle = registry.handle(channel);
            let mut queue = vec![human(61, "first"), human(62, "second")];
            handle.replace_queue(queue.clone(), ctx(TOKEN)).await;
            let captured = expected(&handle).await;
            let mut _lease = None;
            match row {
                "unchanged" => {}
                "reservation" => _lease = handle.take_next_soft(ctx(TOKEN)).await.dispatch_lease,
                _ => {
                    change(row, &mut queue);
                    handle.replace_queue(queue, ctx(TOKEN)).await;
                }
            }
            let before = held(&handle, channel).await;
            let purged = purge(&handle, TOKEN, captured).await;
            if row == "unchanged" {
                assert_eq!(outcome(&purged), (None, vec![61, 62]), "{row}");
            } else {
                assert_eq!(
                    outcome(&purged),
                    (Some(PurgeStage::Refused), vec![]),
                    "{row}"
                );
                assert_eq!(
                    held(&handle, channel).await,
                    before,
                    "{row}: the change stays"
                );
            }
            rows += 1;
        }
        assert_eq!(rows, CHANGES.len());
    });
}
