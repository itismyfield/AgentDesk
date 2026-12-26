use super::super::queued_head::v2::source_admission::{AdmitError, Admitted};
use super::super::*;
use crate::services::tui_prompt_dedupe::terminal_sources::{self as disposition, InjectionOutcome};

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
    handle.v2_ensure_channel(&context(), channel).await.unwrap();
    let pending = |input: &Intervention| {
        pending_queue_persistence::pending_queue_item_from_intervention(
            input,
            channel,
            None,
            std::time::SystemTime::now(),
            Instant::now(),
        )
    };
    let refused = handle
        .v2_admit_ticket(pending(&item(6_845_202)), "delivered-source".into())
        .await;
    assert!(matches!(
        refused,
        Ok(Admitted::Duplicate) | Err(AdmitError::SourceAlreadyKnown)
    ));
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
    let admitted = handle
        .v2_admit_ticket(pending(&merged), "merged-source".into())
        .await;
    assert!(matches!(
        admitted,
        Ok(Admitted::Queued | Admitted::RetainedOpaque)
    ));
    assert!(!started);
    assert!(snapshot.cancel_token.is_none());
    assert_eq!(snapshot.queue_depth(), 0);
    let held = handle
        .v2_request(|slot| {
            let snapshot = &slot.as_ref().ok_or("owner unavailable")?.snapshot;
            Ok(snapshot.held_sources().owed)
        })
        .await
        .unwrap();
    assert!(held.contains(&6_845_203));
}
