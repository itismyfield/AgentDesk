use std::future::Future;
use std::path::PathBuf;
use std::sync::MutexGuard;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::*;
use crate::services::turn_orchestrator::test_support::{
    AGENTDESK_ROOT_DIR_ENV, fail_queue_saves, lock_test_env,
};

const TOKEN: &str = "queued-head";
const GENERATION: u64 = 5;

struct Root {
    _dir: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

impl Drop for Root {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
    }
}

fn root() -> Root {
    let lock = lock_test_env();
    let dir = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, dir.path()) };
    Root {
        _dir: dir,
        _lock: lock,
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(future)
}

fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN, None)
}

/// A person's plain text as intake queues it: one marked source, segments left to the actor.
fn human(id: u64, author: u64, text: &str) -> Intervention {
    let source = SourceMessageQueuedGeneration::user_instruction(MessageId::new(id), GENERATION);
    Intervention {
        author_id: UserId::new(author),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: GENERATION,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![source],
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: true,
        pending_uploads: Vec::new(),
    }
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

/// Appends `item` to the channel's queue file and keeps the actor's metadata and head, as a
/// restore finds an item its boot read saw and the actor has not absorbed.
pub(super) fn plant(token: &str, channel: ChannelId, item: &Intervention) {
    let provider = ProviderKind::Claude;
    let save = crate::services::turn_orchestrator::save_channel_queue;
    save(
        &provider,
        "planted",
        channel,
        std::slice::from_ref(item),
        None,
    )
    .unwrap();
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    let path = |token: &str| (root.join("claude").join(token)).join(format!("{channel}.json"));
    let read = |token: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path(token)).unwrap()).unwrap()
    };
    let planted = read("planted")[0].clone();
    let mut file = read(token);
    let items = match file.is_array() {
        true => &mut file,
        false => &mut file["items"],
    };
    items.as_array_mut().unwrap().push(planted);
    std::fs::write(path(token), serde_json::to_string_pretty(&file).unwrap()).unwrap();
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

/// A reservation a restart finds never reached the pane: the head is released and dispatched.
#[test]
fn a_reserved_head_found_by_a_restart_is_released_unsent() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_813_012);
        let head = human(12, 7, "status?");
        let live = ChannelMailboxRegistry::default();
        assert!(
            live.handle(channel)
                .enqueue(head.clone(), ctx())
                .await
                .enqueued
        );
        let _held = reserve(&live.handle(channel), &head).await;

        let restart = ChannelMailboxRegistry::default();
        assert_eq!(taken(&restart.handle(channel)).await, Some(12));
        assert!(
            disk(channel).is_null(),
            "the released head left as a plain dequeue"
        );
    });
}

/// A head that may have been pasted becomes Unknown after a restart; nothing takes it, claims
/// it or starts ahead of it, and the next write records Unknown.
#[test]
fn a_possibly_sent_head_found_by_a_restart_is_unknown_and_never_resubmitted() {
    let _root = root();
    block_on(async {
        let channel = ChannelId::new(6_813_013);
        let head = human(13, 7, "status?");
        let live = ChannelMailboxRegistry::default();
        let handle = live.handle(channel);
        assert!(handle.enqueue(head.clone(), ctx()).await.enqueued);
        let ticket = reserve(&handle, &head).await;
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
        assert_eq!(
            queued(&restart)
                .await
                .iter()
                .map(|q| q.0)
                .collect::<Vec<_>>(),
            [13, 14]
        );
    });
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
