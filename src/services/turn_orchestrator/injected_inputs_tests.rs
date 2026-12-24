use super::*;
use crate::services::discord::inject_disposition::InjectionOutcome;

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

/// The actor never takes a delivered message back, by enqueue or by start, yet still takes
/// input that merges it with a message not yet delivered.
#[tokio::test]
async fn an_injected_message_is_neither_enqueued_nor_started_again() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = ChannelId::new(6_845_201);
    let handle = ChannelMailboxRegistry::default().handle(channel);
    let (delivered, observed) = (MessageId::new(6_845_202), InjectionOutcome::Observed);
    disposition::note_terminal(
        &ProviderKind::Claude,
        channel,
        Some(delivered),
        observed,
        Instant::now(),
    );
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
