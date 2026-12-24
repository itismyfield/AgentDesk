use super::retry_state::{merge_catch_up_retry_state, rebase_retry_to_scan_progress};
use super::*;

pub(super) const RECENT_LIMIT: u8 = 20;

// Run unanswered-message recovery after phase one has retained its barriers.
pub(super) async fn scan_channel<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    candidate: &CatchUpChannelCandidate,
    state: &mut SweepState,
    binding: &mut Option<RuntimeChannelBindingStatus>,
    bots: &SweepBotIds,
    reusable_recent: Option<Vec<serenity::Message>>,
) -> usize {
    let CatchUpDeps {
        api,
        shared,
        provider,
        ..
    } = context.deps;
    let scan_instant = context.scan_instant;
    let current_bot_user_id = context.current_bot_user_id;
    let SweepState {
        consumed_retry_states_this_cycle,
        unowned_channels,
        incomplete_recent_channels,
        ttl_retired_channels,
        open_barriers,
        phase1_read_through,
    } = state;
    let channel_id = candidate.channel_id;
    if unowned_channels.contains(&channel_id)
        || incomplete_recent_channels.contains(&channel_id)
        || ttl_retired_channels.contains(&channel_id)
    {
        return 0;
    }

    let Some(mut channel_scan) = try_channel_scan(shared, channel_id, None) else {
        return 0;
    };
    match resolve_scan_binding(context, channel_id, binding).await {
        RuntimeChannelBindingStatus::Owned => {}
        RuntimeChannelBindingStatus::Unowned => {
            retire_unowned_candidate(shared, provider, candidate, channel_scan);
            consumed_retry_states_this_cycle.remove(&channel_id);
            open_barriers.remove(&channel_id);
            return 0;
        }
        RuntimeChannelBindingStatus::Unknown => return 0,
    }

    // Fetch last 20 messages (newest first — default Discord order)
    let recent = match reusable_recent {
        Some(messages) => messages,
        None => match api
            .fetch_messages(channel_id, CatchUpFetchRequest::new(RECENT_LIMIT))
            .await
        {
            Ok(msgs) => msgs,
            Err(e) => {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(target: "agentdesk::services::discord::catch_up",
                    "  [{ts}] ⚠ catch-up phase2: failed to fetch recent messages for channel {channel_id}: {e}"
                );
                if e.contains("Missing Access") || e.contains("Unknown Channel") {
                    scan_progress::remove(provider, channel_id);
                    if let Some(path) = candidate.checkpoint_path.as_ref() {
                        let _ = fs::remove_file(path);
                    }
                }
                return 0;
            }
        },
    };

    if recent.is_empty() {
        return 0;
    }

    let last_bot_idx = recent.iter().position(|m| {
        Some(m.author.id.get()) == current_bot_user_id && !m.content.trim().is_empty()
    });

    let Some(last_bot_idx) = last_bot_idx else {
        return 0;
    };
    let live_checkpoint = shared.last_message_ids.get(&channel_id).map(|v| *v);
    let unrecorded = live_checkpoint
        .or_else(|| phase1_read_through.get(&channel_id).copied())
        .map_or(0, |checkpoint| {
            let floor = (phase1_read_through.get(&channel_id))
                .map_or(checkpoint, |&read| read.max(checkpoint));
            let past = recent.iter().take_while(|m| m.id.get() > floor).count();
            (recent[..past].iter())
                .rposition(|m| Some(m.author.id.get()) != current_bot_user_id)
                .map_or(0, |oldest_input| oldest_input + 1)
        });
    let slice_end = last_bot_idx.max(unrecorded);
    if slice_end == 0 {
        return 0;
    }
    let last_bot_response_id = recent[last_bot_idx].id.get();
    let unanswered_slice = &recent[..slice_end];
    let scan_after = scan_progress::read(provider, channel_id);
    let receipt_end =
        unanswered_slice.partition_point(|msg| scan_after.is_none_or(|after| msg.id.get() > after));
    let Some(shared_delivered_ids) = settled_ledger_consult::shared_delivered_ids(
        shared.pg_pool.as_ref(),
        channel_id,
        &unanswered_slice[..receipt_end],
        "phase2",
    )
    .await
    else {
        channel_scan.rearm_after_receipt_failure(provider, |progress| {
            let read_through = progress
                .max(scan_after)
                .max(phase1_read_through.get(&channel_id).copied());
            let first_unread = unanswered_slice[..receipt_end]
                .iter()
                .rev()
                .map(|msg| msg.id.get())
                .find(|&id| read_through.is_none_or(|read| id > read))?;
            let mut retry = CatchUpRetryState::new_at(first_unread - 1, scan_instant);
            retry.phase2_range = Some((first_unread, recent[0].id.get()));
            let prior = consumed_retry_states_this_cycle
                .get(&channel_id)
                .copied()
                .filter(|state| !state.is_exhausted_hold())
                .map(|prior| {
                    read_through.map_or(prior, |after| rebase_retry_to_scan_progress(prior, after))
                });
            Some(merge_catch_up_retry_state(prior, retry))
        });
        return 0;
    };
    let barrier = open_barriers.get(&channel_id).map(|r| r.barrier);
    let frontier = Phase2Frontier::new(barrier, last_bot_response_id);
    let mut phase2_checkpoint = frontier.scan_checkpoint(live_checkpoint);
    let phase2_prior = catch_up_retry_prior(
        shared,
        channel_id,
        consumed_retry_states_this_cycle.get(&channel_id).copied(),
    );
    if let Some(hold) = phase2_prior.filter(|state| state.is_exhausted_hold()) {
        phase2_checkpoint = Some(hold.checkpoint);
    }
    let phase2_checkpoint_start = phase2_checkpoint;
    let mut progress = recovery::Unanswered {
        frontier,
        checkpoint: phase2_checkpoint,
        read_through: phase1_read_through.get(&channel_id).copied(),
        consumed_retry: consumed_retry_states_this_cycle.get(&channel_id).copied(),
        retry_after: None,
        stats: Phase2RecoveryStats {
            returned: recent.len(),
            discovered: unanswered_slice.len(),
            ..Default::default()
        },
    };
    recovery::recover_messages(
        context,
        channel_id,
        &mut channel_scan,
        bots,
        recovery::History {
            scanned: &recent,
            delivered: shared_delivered_ids,
            retry: phase2_prior,
        },
        unanswered_slice.iter().rev(),
        recovery::Phase::Unanswered(&mut progress),
    )
    .await;
    let recovery::Unanswered {
        frontier,
        checkpoint: phase2_checkpoint,
        retry_after: phase2_retry_after,
        stats,
        ..
    } = progress;

    if let Some(newest) = frontier.durable() {
        advance_last_message_checkpoint(shared, provider, channel_id, MessageId::new(newest));
    }
    channel_scan.settled(frontier.durable());
    frontier.retain_into(open_barriers, channel_id, phase2_checkpoint);
    finish_hold_scan(
        shared,
        channel_id,
        phase2_prior,
        frontier.durable(),
        open_barriers.get(&channel_id).copied(),
    );
    if stats.deferred > 0 && phase2_retry_after.is_none() {
        open_barriers
            .entry(channel_id)
            .and_modify(|r| r.exhausted = true);
    }

    if stats.enqueued > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 CATCH-UP phase2: recovered {} unanswered message(s) for channel {}",
            stats.enqueued,
            channel_id
        );
    }

    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(target: "agentdesk::services::discord::catch_up",
        "  [{ts}] 🔍 catch-up phase2 scan: channel={} returned={} discovered={} eligible={} duplicate={} skipped={} enqueued={} deferred={} checkpoint_start={:?} checkpoint_final={:?} retry_after={:?}",
        channel_id,
        stats.returned,
        stats.discovered,
        stats.eligible,
        stats.duplicate,
        stats.skipped,
        stats.enqueued,
        stats.deferred,
        phase2_checkpoint_start,
        phase2_checkpoint,
        phase2_retry_after,
    );
    stats.enqueued
}

#[cfg(test)]
pub(super) async fn run<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    candidates: &BTreeMap<u64, CatchUpChannelCandidate>,
    state: &mut SweepState,
) {
    let bots = SweepBotIds::resolve(context).await;
    for candidate in candidates.values() {
        let allowed = o_threads::candidate_allowed(
            &*context.deps.shared.settings.read().await,
            context.deps.provider,
            candidate,
            &context.foreign_channels,
        );
        if allowed {
            scan_channel(context, candidate, state, &mut None, &bots, None).await;
        }
    }
}
