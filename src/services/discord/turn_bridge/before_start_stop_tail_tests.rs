//! A policy close's tail is owned by its exact ledger entry: a sealed commit resumes once without
//! asking the mailbox again, and its channel cleanup runs only while no successor claimed.
use super::policy::{assert_released, panic_once_at};
use super::*;
use crate::services::discord::turn_finalizer::{
    FinalizeContext, FinalizeOutcome, PolicyCloseOutcome, TerminalEvent,
};
use crate::services::turn_orchestrator::policy_close::tail::{PolicyTailDecision, PolicyTailSkip};
use crate::services::turn_orchestrator::policy_close::test_hooks::{Loss, Probe, Stage};
use crate::services::turn_orchestrator::policy_close::{
    Point, PolicyClear, PolicyRetain, PolicyStage,
};
use futures::FutureExt;
use std::sync::Mutex;

const GRANTED: Option<PolicyTailDecision> = Some(PolicyTailDecision::Granted);
const SUCCESSOR: Option<PolicyTailDecision> = Some(PolicyTailDecision::Skipped(
    PolicyTailSkip::SuccessorObserved,
));

/// The channel's parent and its counter-model role channel.
fn route_of(close: &Close) -> (ChannelId, ChannelId) {
    let channel = close.row.channel_id;
    (
        ChannelId::new(channel + 3_000_000_000),
        ChannelId::new(channel + 4_000_000_000),
    )
}

/// A claimed turn's route as intake publishes it after its claim.
fn publish(close: &Close, parent: ChannelId, role: ChannelId) {
    let dispatch = &close.shared.dispatch;
    dispatch.thread_parents.insert(parent, close.channel());
    dispatch.role_overrides.insert(close.channel(), role);
}

fn routed(close: &Close, parent: ChannelId) -> (Option<ChannelId>, Option<ChannelId>) {
    let dispatch = &close.shared.dispatch;
    (
        dispatch.thread_parents.get(&parent).map(|thread| *thread),
        dispatch
            .role_overrides
            .get(&close.channel())
            .map(|role| *role),
    )
}

fn recovery_done(close: &Close) -> bool {
    let mailbox = close.shared.mailbox_peek(close.channel()).unwrap();
    mailbox.recovery_done().wait().now_or_never().is_some()
}

fn ticket_released(probe: &Probe) -> bool {
    probe
        .ticket()
        .expect("the ledger ticket")
        .upgrade()
        .is_none()
}

fn read(probe: &Probe, points: &[Point]) -> Vec<u64> {
    probe.snapshot().judge(probe.request, points).unwrap()
}

const TAIL: [Point; 4] = [
    Point::MailboxCommitted,
    Point::QueueExit,
    Point::FinalizeEntered,
    Point::FinalizeReturned,
];

/// Starts another turn with its +1 in the close's channel.
async fn start_successor(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    message: u64,
) -> Arc<CancelToken> {
    let successor = Arc::new(CancelToken::new());
    assert!(
        discord::mailbox_try_start_turn_kinded(
            shared,
            channel,
            successor.clone(),
            UserId::new(1),
            MessageId::new(message),
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
        )
        .await
    );
    discord::increment_global_active(shared, "successor");
    successor
}

/// On another thread while the close's finalizer waits at its seam: a successor claims the channel,
/// starts its recovery cycle, then publishes its route, with the same role channel.
fn successor_at_seam(close: &Close, parent: ChannelId, role: ChannelId) -> (Raced, SeamHook) {
    let slot = Raced::default();
    let (shared, channel, message) = (close.shared.clone(), close.channel(), close.row.user_msg_id);
    let (handle, raced) = (tokio::runtime::Handle::current(), slot.clone());
    let hook = at_seam(move || {
        let (shared, handle) = (shared.clone(), handle.clone());
        let successor = std::thread::spawn(move || {
            handle.block_on(async move {
                let successor = start_successor(&shared, channel, message + 9).await;
                shared
                    .mailbox_peek(channel)
                    .unwrap()
                    .recovery_done()
                    .reset();
                shared.dispatch.thread_parents.insert(parent, channel);
                shared.dispatch.role_overrides.insert(channel, role);
                successor
            })
        });
        *raced.lock().unwrap() = Some(successor.join().unwrap());
    });
    (slot, hook)
}

type Raced = Arc<Mutex<Option<Arc<CancelToken>>>>;
type SeamHook = Box<dyn FnMut(Stage) + Send>;

/// A stage hook that runs `work` once, at the finalizer's seam before the tail.
fn at_seam(work: impl FnOnce() + Send + 'static) -> SeamHook {
    let mut work = Some(work);
    Box::new(move |stage| {
        if stage == Stage::BeforeFinalize {
            if let Some(work) = work.take() {
                work();
            }
        }
    })
}

/// What a skipped tail must leave: the successor's slot, route and recovery cycle.
async fn assert_successor_kept(
    close: &Close,
    successor: &Arc<CancelToken>,
    parent: ChannelId,
    role: ChannelId,
    case: &str,
) {
    let slot = close.slot().await.expect("the successor holds the slot");
    assert!(
        Arc::ptr_eq(&slot, successor),
        "{case}: the successor's token"
    );
    assert!(!successor.cancelled.load(Ordering::Relaxed), "{case}");
    assert_eq!(
        routed(close, parent),
        (Some(close.channel()), Some(role)),
        "{case}: route"
    );
    assert!(
        !recovery_done(close),
        "{case}: the successor's recovery cycle stays open"
    );
}

/// A commit whose reply is lost settles on the first attempt from its sealed ticket: the granted
/// tail takes the episode's parent route once, and publishes one release.
#[tokio::test(flavor = "current_thread")]
async fn s2f_reply_loss_settles_from_the_sealed_ticket() {
    for queued in [true, false] {
        let close = Close::open(5_342_001, |_| {}).await;
        let (parent, role) = route_of(&close);
        publish(&close, parent, role);
        let queue = if queued {
            close.other_turn_and_queue().await
        } else {
            Vec::new()
        };
        let acked = close.acked().await;
        let intent = close.intent(acked);
        let probe = intent.request.trace.probe();
        probe.lose(Loss::MailboxReply);
        let mut events = close.events();
        let holders = Arc::strong_count(&close.actor);
        let outcome = close.submit(intent).await;
        let case = format!("queued={queued}");
        assert!(
            matches!(outcome, PolicyCloseOutcome::Settled),
            "{case}: {outcome:?}"
        );
        assert_eq!(probe.tail(), GRANTED, "{case}");
        assert_eq!(read(&probe, &TAIL), [1, 1, 1, 1], "{case}");
        assert_eq!(close.released(&mut events), 1, "{case}: one release edge");
        assert!(recovery_done(&close), "{case}");
        assert_eq!(
            close.durable().map(|_| ()),
            None,
            "{case}: the receipt is gone"
        );
        assert!(close.slot().await.is_none(), "{case}");
        assert_eq!(close.active(), usize::from(queued), "{case}: one debit");
        assert_eq!(
            Arc::strong_count(&close.actor),
            holders - 1,
            "{case}: the token is let go"
        );
        assert!(
            ticket_released(&probe),
            "{case}: the ledger dropped its commit"
        );
        let (parent_route, kept_role) = routed(&close, parent);
        assert_eq!(parent_route, None, "{case}: the parent route is released");
        if queued {
            // The queued input runs under the same role.
            assert_eq!(kept_role, Some(role), "{case}");
            assert_eq!(close.queued().await, queue, "{case}");
        } else {
            assert_eq!(kept_role, None, "{case}: nothing runs after it");
            assert!(close.queued().await.is_empty(), "{case}");
        }
    }
}

/// B, the next herdr episode on the close's channel, settles its own close through the bridge, so
/// the mailbox's one-slot witness now names B.
async fn settle_next_episode(close: &Close, offset: u64) -> InflightTurnState {
    let channel = close.channel();
    let (b_actor, owner) = prepared(ProviderKind::Claude, channel.get());
    let mut b_row = close.row.clone();
    b_row.user_msg_id += offset;
    b_row.current_msg_id += offset;
    b_row.turn_nonce = b_actor.turn_nonce().map(str::to_owned);
    assert!(
        discord::mailbox_try_start_turn_kinded(
            &close.shared,
            channel,
            b_actor.clone(),
            UserId::new(1),
            MessageId::new(b_row.user_msg_id),
            crate::services::turn_orchestrator::ActiveTurnKind::UserOrAgent
        )
        .await
    );
    discord::increment_global_active(&close.shared, "episode_b");
    discord::inflight::save_inflight_state(&b_row).unwrap();
    actual_fresh_exit(b_actor.clone(), owner, ProviderKind::Claude, true).await;
    let ExitDecision::PolicyClose(b_proof) = seal_exit(&b_actor, false, false) else {
        panic!("positive proof required");
    };
    let generation = close.shared.restart.current_generation;
    let b_key = TurnKey::new(channel, b_row.user_msg_id, generation)
        .with_episode_nonce(b_row.turn_nonce.as_deref());
    let provider = ProviderKind::Claude;
    close
        .fin
        .register_start(b_key, provider, RelayOwnerKind::None, &close.shared);
    let b_close = (&b_proof, MessageId::new(b_row.current_msg_id));
    let consumed = consume(
        &close.shared,
        &close.fin,
        &b_actor,
        &b_row,
        b_close,
        shown(),
    );
    assert!(consumed.await, "B settles its own close");
    b_row
}

/// A finalized close whose ACK alone was lost, its witness displaced by B: the re-ask confirms the
/// release receipt-only and runs no tail, queue exit or release again.
#[tokio::test(flavor = "current_thread")]
async fn s2f_ack_loss_after_the_tail_is_a_duplicate_without_a_tail() {
    let close = Close::open(5_342_008, |_| {}).await;
    let acked = close.acked().await;
    let intent = close.intent(acked.clone());
    intent.request.trace.probe().lose(Loss::Ack);
    let mut events = close.events();
    assert!(matches!(
        close.submit(intent).await,
        PolicyCloseOutcome::Unconfirmed(PolicyStage::FinalizerAck)
    ));
    assert_eq!(close.released(&mut events), 1);
    settle_next_episode(&close, 4).await;
    let queued = close.other_turn_and_queue().await;
    let (slot, active) = (close.slot().await, close.active());
    let _ = close.released(&mut events);
    let intent = close.intent(acked);
    let probe = intent.request.trace.probe();
    let outcome = close.submit(intent).await;
    assert!(
        matches!(outcome, PolicyCloseOutcome::DuplicateConfirmed),
        "{outcome:?}"
    );
    assert_eq!(probe.stages(), [Stage::BeforeClaim], "the receipt-only arm");
    assert_eq!(read(&probe, &TAIL[..3]), [0, 0, 0]);
    assert_eq!(probe.tail(), None, "no tail ran");
    assert_eq!(
        close.slot().await.map(|s| Arc::as_ptr(&s)),
        slot.map(|s| Arc::as_ptr(&s))
    );
    assert_eq!(close.active(), active);
    assert_eq!(close.queued().await, queued);
    assert_eq!(close.released(&mut events), 0);
}

/// An exact release of A's own token through the finalizer.
async fn finish_exactly(close: &Close, user_msg_id: u64, nonce: Option<String>) {
    let generation = close.shared.restart.current_generation;
    let key = TurnKey::new(close.channel(), user_msg_id, generation);
    let outcome = close
        .fin
        .submit_terminal_with_episode_nonce(
            key,
            close.shared.provider.clone(),
            TerminalEvent::Complete,
            FinalizeContext::bridge(),
            nonce,
            close.shared.clone(),
        )
        .await;
    assert!(
        matches!(
            outcome,
            FinalizeOutcome::Finalized {
                removed_token: Some(_),
                ..
            }
        ),
        "the exact terminal releases its own token"
    );
}
