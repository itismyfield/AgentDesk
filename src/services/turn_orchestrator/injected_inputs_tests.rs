//! The injection order reservation at the actor API: what it withholds, how it settles, and how
//! it ends when its owner or its result goes missing.
use super::*;

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 1,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("input {id}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

fn context() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, "inject-order-test", None)
}

async fn queued(handle: &ChannelMailboxHandle) -> Vec<u64> {
    let queue = handle.snapshot().await.intervention_queue;
    queue.iter().map(|item| item.message_id.get()).collect()
}

async fn reserved(
    handle: &ChannelMailboxHandle,
    message_id: Option<MessageId>,
    claim: ExpectedClaim,
) -> InjectionTicket {
    match handle.reserve_injection(message_id, claim, context()).await {
        ReserveOutcome::Reserved(ticket) => ticket,
        other => panic!("reservation refused: {other:?}"),
    }
}

async fn hand_back(
    handle: &ChannelMailboxHandle,
    ticket: InjectionTicket,
    id: u64,
) -> SettleOutcome {
    let settlement = InjectionSettlement::HandBack(Box::new(item(id)));
    handle
        .settle_injected_input(ticket, settlement, context())
        .await
}

/// A mailbox whose task takes each message and answers nothing, or answers through `forward`.
fn fixture(
    forward: Option<ChannelMailboxHandle>,
) -> (ChannelMailboxHandle, tokio::task::JoinHandle<usize>) {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let handle = ChannelMailboxHandle {
        sender,
        recovery_done: Arc::new(RecoveryDoneSignal::new()),
    };
    let task = tokio::spawn(async move {
        let mut received = 0;
        while let Some(msg) = receiver.recv().await {
            received += 1;
            let (
                Some(actor),
                ChannelMailboxMsg::Injection(InjectionMsg::Settle {
                    ticket,
                    settlement,
                    persistence,
                    reply,
                    ..
                }),
            ) = (forward.as_ref(), msg)
            else {
                continue;
            };
            let landed = actor
                .settle_injected_input(ticket, settlement, persistence)
                .await;
            assert!(matches!(landed, SettleOutcome::Committed { .. }));
            drop(reply);
        }
        received
    });
    (handle, task)
}

/// Sent but unanswered, dropped unread or written with the answer lost, is no success and no
/// resend; a ticket dropped unanswered orphans its reservation, so later input moves again.
#[tokio::test]
async fn a_sent_handback_without_an_answer_is_unknown_and_never_resent() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let mut observed = Vec::new();
    for (case, channel) in [("dropped", 6_845_171), ("answer_lost", 6_845_172)] {
        let channel = ChannelId::new(channel);
        let actor = ChannelMailboxRegistry::default().handle(channel);
        let ticket = reserved(&actor, None, None).await;
        assert!(actor.enqueue(item(1), context()).await.enqueued);
        let forward = (case == "answer_lost").then(|| actor.clone());
        let (relay, task) = fixture(forward);
        let handed = relay.hand_back_injected_input(ticket, item(2), context());
        let result = handed.await.map(|events| events.len());
        drop(relay);
        let sends = task.await.expect("fixture");
        let queue = queued(&actor).await;
        let head = actor.take_next_soft(context()).await.intervention;
        let head = head.map(|item| item.message_id.get());
        observed.push(format!(
            "{case}: {result:?} sends={sends} {queue:?} head={head:?}"
        ));
    }
    assert_eq!(
        observed,
        [
            "dropped: Err(\"handback_unknown\") sends=1 [1] head=Some(1)",
            "answer_lost: Err(\"handback_unknown\") sends=1 [2, 1] head=Some(2)",
        ]
    );
}

/// A Discord message's injection, reserved and settled as delivered with `outcome`.
async fn injected(handle: &ChannelMailboxHandle, message: u64, outcome: InjectionOutcome) {
    let ticket = reserved(handle, Some(MessageId::new(message)), None).await;
    let settle = InjectionSettlement::Delivered(outcome);
    let settled = handle.settle_injected_input(ticket, settle, context());
    assert!(matches!(settled.await, SettleOutcome::Committed { .. }));
}

/// The actor never takes a delivered message back, by enqueue or by start, yet still takes
/// input that merges it with a message not yet delivered.
#[tokio::test]
async fn an_injected_message_is_neither_enqueued_nor_started_again() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let handle = ChannelMailboxRegistry::default().handle(ChannelId::new(6_845_201));
    injected(&handle, 6_845_202, InjectionOutcome::Observed).await;
    let refused = handle.enqueue(item(6_845_202), context()).await;
    let token = Arc::new(CancelToken::new());
    let start = handle.try_start_turn_kinded_with_persistence(
        token,
        UserId::new(7),
        MessageId::new(6_845_202),
        ActiveTurnKind::UserOrAgent,
        TurnAdmissionOrder::Immediate,
        context(),
    );
    let started = start.await.started;
    let snapshot = handle.snapshot().await;
    let mut merged = item(6_845_203);
    merged
        .source_message_ids
        .insert(0, MessageId::new(6_845_202));
    let merged = handle.enqueue(merged, context()).await;
    let observed = (
        refused.enqueued,
        refused.refusal_reason,
        started,
        snapshot.cancel_token.is_some(),
        snapshot.intervention_queue.len(),
        merged.enqueued,
    );
    let refusal = Some(EnqueueRefusalReason::AlreadyActiveTurn);
    assert_eq!(observed, (false, refusal, false, false, 0, true));
}
