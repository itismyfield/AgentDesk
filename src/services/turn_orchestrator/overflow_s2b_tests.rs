use super::super::*;

fn human(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(id),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 5,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration::user_instruction(
            MessageId::new(id),
            5,
        )],
        source_text_segments: Vec::new(),
        text: format!("human input {id}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

fn ids(queue: &[Intervention]) -> Vec<u64> {
    queue.iter().map(|item| item.message_id.get()).collect()
}

fn overflow_ids(events: &[QueueExitEvent]) -> Vec<u64> {
    events
        .iter()
        .map(|event| {
            assert!(matches!(event.kind, QueueExitKind::Overflow));
            event.intervention.message_id.get()
        })
        .collect()
}

#[test]
fn s2b_reserved_overflow_protects_head_at_both_enqueue_prunes() {
    let head = human(1);
    let mut queue = vec![head.clone()];
    queue.extend((2..=31).map(human));
    assert_eq!(queue.len(), MAX_INTERVENTIONS_PER_CHANNEL + 1);

    let result = queue_enqueue::enqueue_behind(&mut queue, human(32), None, None, true, false);

    assert!(result.enqueued);
    assert!(!result.merged);
    assert_eq!(overflow_ids(&result.queue_exit_events), [2, 3]);
    assert_eq!(ids(&queue), [vec![1], (4..=32).collect()].concat());
    assert_eq!(QueueIdentity::of(&queue[0]), QueueIdentity::of(&head));
    assert_eq!(queue[0].text, head.text);
}
