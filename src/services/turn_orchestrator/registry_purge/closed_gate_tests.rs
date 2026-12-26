//! A purge-closed actor still answers stale handles, but its channel-keyed disk queue, dispatch
//! marker and `turn_finished` signal are the successor's: no request to it may change them.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures::FutureExt;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::super::test_support::{AGENTDESK_ROOT_DIR_ENV, lock_test_env};
use super::super::{
    ChannelMailboxHandle, ChannelMailboxRegistry, Intervention, QueuePersistenceContext,
    turn_finished_signal,
};
use super::MailboxPurgeOutcome;
use crate::services::provider::{CancelToken, ProviderKind};

const TOKEN_HASH: &str = "c3t0g-closed-gate";
const QUEUED: u64 = 11;
const ACTIVE: u64 = 13;

type Request = fn(ChannelMailboxHandle) -> Pin<Box<dyn Future<Output = ()>>>;

macro_rules! row {
    ($name:literal, |$old:ident| $call:expr) => {{
        let request: Request = |$old| {
            Box::pin(async move {
                let _ = $call.await;
            })
        };
        ($name, request)
    }};
}

/// Every arm that is not a read, sent to the closed actor.
fn rows() -> [(&'static str, Request); 11] {
    [
        row!("Clear", |old| old.clear(p())),
        row!("PurgeQueue", |old| old.purge_queue(p(), false)),
        row!("RestartDrain", |old| old.restart_drain(p())),
        row!("Injection", |old| old.v2_request(|slot| Ok(slot.is_none()))),
        row!("FinishTurn", |old| old.finish_turn(p())),
        row!("HardStop", |old| old.hard_stop()),
        row!("FinishTurnIfMatches", |old| old
            .finish_turn_if_matches(MessageId::new(ACTIVE), p())),
        row!("FinishCancelledTurn", |old| old.finish_cancelled_turn()),
        row!("FinishTurnIfToken", |old| old
            .finish_turn_if_token(None, p())),
        row!("ClearRecoveryMarker", |old| old.clear_recovery_marker()),
        row!("CancelQueued", |old| {
            old.cancel_queued_primary_message(MessageId::new(QUEUED), p())
        }),
    ]
}

fn p() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN_HASH, None)
}

fn item(message_id: u64) -> Intervention {
    super::tests::make_intervention(message_id, "c3t0g")
}

/// Purges `old`, gives the successor a live turn, one queued item and a
/// dispatch marker on disk, sends `request` to `old`, and returns what broke.
async fn violations(channel: ChannelId, request: Request) -> Vec<String> {
    let registry = ChannelMailboxRegistry::default();
    let old = registry.handle(channel);
    assert_eq!(
        registry.remove_idle_entry(channel).await,
        MailboxPurgeOutcome::Removed
    );
    let successor = registry.handle(channel);
    let turn = Arc::new(CancelToken::new());
    let user = UserId::new(7);
    assert!(
        successor
            .try_start_turn(turn, user, MessageId::new(ACTIVE))
            .await
    );
    let (path, namespace) = super::super::queued_head::v2_queue(&p(), channel).unwrap();
    successor.v2_adopt(path.clone(), namespace).await.unwrap();
    let original = super::super::pending_queue_persistence::pending_queue_item_from_intervention(
        &item(QUEUED),
        channel,
        None,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    );
    successor
        .v2_admit_ticket(original, "closed-gate".into())
        .await
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let marker = path.with_extension("dispatch");
    std::fs::write(&marker, b"unsupported").unwrap();

    request(old.clone()).await;

    let mut broken = Vec::new();
    let memory = successor.snapshot().await;
    let queue = successor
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
    if queue != [QUEUED] || std::fs::read(&path).unwrap() != before {
        broken.push(format!("queue={queue:?}"));
    }
    if std::fs::read(&marker).unwrap() != b"unsupported" {
        broken.push("marker removed".to_string());
    }
    if turn_finished_signal(channel)
        .wait()
        .now_or_never()
        .is_some()
    {
        broken.push("turn_finished latched".to_string());
    }
    if memory.cancel_token.is_none() {
        broken.push("active turn released".to_string());
    }
    if old.v2_request(|slot| Ok(slot.is_none())).await.is_ok() {
        broken.push("closed actor took work".to_string());
    }
    std::fs::remove_file(marker).unwrap();
    let _ = successor.hard_stop().await;
    let _ = successor.purge_queue(p(), false).await;
    broken
}

/// T-P6 — every request that is not a read and reaches a purge-closed actor
/// leaves the successor's channel state untouched.
#[test]
fn purge_closed_actor_never_mutates_successor_channel_state() {
    let _lock = lock_test_env();
    let root = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var(AGENTDESK_ROOT_DIR_ENV, root.path()) };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let broken: Vec<_> = runtime.block_on(async {
        let mut broken = Vec::new();
        for (index, (name, request)) in rows().into_iter().enumerate() {
            let channel = ChannelId::new(95_951_301 + index as u64);
            let row = violations(channel, request).await;
            if !row.is_empty() {
                broken.push(format!("{name}: {}", row.join(", ")));
            }
        }
        broken
    });
    unsafe { std::env::remove_var(AGENTDESK_ROOT_DIR_ENV) };
    assert!(
        broken.is_empty(),
        "a purge-closed actor changed successor state:\n{}",
        broken.join("\n")
    );
}
