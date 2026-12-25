use super::active_source_dedup::settle_completed_sources;
use super::*;

/// A `reserved_front` head is never the merge target.
pub(super) fn enqueue_behind(
    queue: &mut Vec<Intervention>,
    mut intervention: Intervention,
    active_user_message_id: Option<MessageId>,
    settlement: Option<(&ProviderKind, ChannelId)>,
    reserved_front: bool,
    history: bool,
) -> EnqueueInterventionResult {
    let mut queue_exit_events = overflow::drain_head_overflow_behind(queue, reserved_front);
    ensure_source_message_ids(&mut intervention);

    if intervention_sources_all_match_active(&intervention, active_user_message_id) {
        return EnqueueInterventionResult::refused(
            EnqueueRefusalReason::AlreadyActiveTurn,
            queue_exit_events,
        );
    }
    if let Some(active_id) = intervention_has_active_source(&intervention, active_user_message_id) {
        strip_source_message_id_from_intervention(&mut intervention, active_id);
    }

    if queue
        .iter()
        .any(|item| item.source_message_ids.contains(&intervention.message_id))
    {
        return EnqueueInterventionResult::refused(
            EnqueueRefusalReason::SourceIdAlreadyQueued,
            queue_exit_events,
        );
    }

    if history {
        let mut at = queue.len();
        while at > usize::from(reserved_front)
            && queue[at - 1].queued_generation == intervention.queued_generation
            && queue[at - 1].message_id > intervention.message_id
        {
            at -= 1;
        }
        if at != queue.len() {
            queue.insert(at, intervention);
            queue_exit_events.extend(overflow::drain_head_overflow_behind(queue, reserved_front));
            return EnqueueInterventionResult {
                enqueued: true,
                merged: false,
                refusal_reason: None,
                queue_exit_events,
                persistence_error: None,
            };
        }
    }

    // An input carrying a retry budget never absorbs a later one, by merge or by equal text.
    let last_budgeted = settlement
        .zip(queue.last())
        .is_some_and(|((provider, channel), last)| {
            crate::services::discord::busy_followup_retry_store::carries_retry_budget(
                provider, channel, last,
            )
        });
    if let Some(last) = queue.last().filter(|_| !last_budgeted) {
        if last.author_id == intervention.author_id
            && intervention
                .source_message_queued_generations
                .iter()
                .all(|source| {
                    source.origin_id.is_none() && source.origin.as_deref() != Some("http_start")
                })
            && last.text == intervention.text
            && last.reply_context == intervention.reply_context
            && last.has_reply_boundary == intervention.has_reply_boundary
            && last.pending_uploads == intervention.pending_uploads
            && intervention_age_since(last, &intervention) <= INTERVENTION_DEDUP_WINDOW
        {
            return EnqueueInterventionResult::refused(
                EnqueueRefusalReason::LastItemDedup,
                queue_exit_events,
            );
        }
    }

    // A reserved queued head keeps its payload, so later input queues behind it instead.
    let merge_index = (queue.len().checked_sub(1))
        .filter(|index| !(reserved_front && *index == 0) && !last_budgeted);
    if let Some(index) = merge_index
        && queue[index].merges_with(&intervention)
        && let Some((provider, channel_id)) = settlement
    {
        // Retire already visible completions before appending the new input.
        let mut candidate = queue.split_off(index);
        queue_exit_events.extend(settle_completed_sources(
            &mut candidate,
            Some(provider),
            channel_id,
        ));
        queue.extend(candidate);
    }

    if let Some(last) = merge_index.and_then(|index| queue.get_mut(index)) {
        ensure_source_message_ids(last);
        if last.merges_with(&intervention) {
            let incoming_text_segments = intervention.source_text_segments();
            last.message_id = intervention.message_id;
            last.queued_generation = intervention.queued_generation;
            push_unique_message_ids(
                &mut last.source_message_ids,
                intervention.source_message_ids.into_iter(),
            );
            push_unique_source_message_queued_generations(
                &mut last.source_message_queued_generations,
                intervention.source_message_queued_generations.into_iter(),
            );
            push_unique_source_text_segments(
                &mut last.source_text_segments,
                incoming_text_segments,
            );
            last.text = join_source_text_segments(&last.source_text_segments);
            last.created_at = intervention.created_at;
            last.pending_uploads.extend(intervention.pending_uploads);
            return EnqueueInterventionResult {
                enqueued: true,
                merged: true,
                refusal_reason: None,
                queue_exit_events,
                persistence_error: None,
            };
        }
    }

    queue.push(intervention);
    queue_exit_events.extend(overflow::drain_head_overflow_behind(queue, reserved_front));
    EnqueueInterventionResult {
        enqueued: true,
        merged: false,
        refusal_reason: None,
        queue_exit_events,
        persistence_error: None,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn enqueue_intervention(
    queue: &mut Vec<Intervention>,
    intervention: Intervention,
    active_user_message_id: Option<MessageId>,
) -> EnqueueInterventionResult {
    enqueue_behind(
        queue,
        intervention,
        active_user_message_id,
        None,
        false,
        false,
    )
}
