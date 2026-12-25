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
        fully_read_channels,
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
                fully_read_channels.remove(&channel_id);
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

    let newest = recent.first().map(|message| message.id.get());
    if newest > scan_progress::read(provider, channel_id) {
        fully_read_channels.remove(&channel_id);
    }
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
    let checkpoint =
        live_checkpoint.map(|checkpoint| settled_frontier::clamp_retry_cursor(checkpoint, barrier));
    let mut progress = recovery::Scan {
        scan_checkpoint: checkpoint.or(Some(last_bot_response_id)),
        unanswered: Some(recovery::Unanswered {
            checkpoint,
            read_through: phase1_read_through.get(&channel_id).copied(),
        }),
        frontier: SettledFrontier::behind(barrier),
        stats: CatchUpScanStats {
            returned: recent.len(),
            ..Default::default()
        },
        ..Default::default()
    };
    let phase2_prior = recovery::recover_messages(
        context,
        channel_id,
        &mut channel_scan,
        bots,
        recovery::History {
            scanned: &recent,
            delivered: shared_delivered_ids,
            consumed_retry: consumed_retry_states_this_cycle.get(&channel_id).copied(),
        },
        unanswered_slice.iter().rev(),
        &mut progress,
    )
    .await;
    let recovery::Scan {
        scan_checkpoint,
        frontier,
        retry_exhausted,
        stats,
        ..
    } = progress;
    let durable = frontier.newest();
    if let Some(newest) = durable {
        advance_last_message_checkpoint(shared, provider, channel_id, MessageId::new(newest));
    }
    channel_scan.settled(durable);
    if let Some(retained) = frontier.retained_barrier(scan_checkpoint, retry_exhausted) {
        open_barriers
            .entry(channel_id)
            .and_modify(|open| {
                if retained.barrier < open.barrier {
                    open.barrier = retained.barrier;
                    open.retry_after = open.retry_after.min(retained.retry_after);
                }
                open.exhausted |= retained.exhausted;
            })
            .or_insert(retained);
    }
    finish_hold_scan(
        shared,
        channel_id,
        phase2_prior,
        durable,
        open_barriers.get(&channel_id).copied(),
    );

    let ts = chrono::Local::now().format("%H:%M:%S");
    if stats.recovered > 0 {
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 CATCH-UP phase2: recovered {} unanswered message(s) for channel {}",
            stats.recovered,
            channel_id
        );
    }
    tracing::info!(target: "agentdesk::services::discord::catch_up",
        "  [{ts}] 🔍 catch-up phase2 scan: channel={} unanswered={} stats={:?} checkpoint_start={:?} durable={:?} retry_exhausted={}",
        channel_id,
        unanswered_slice.len(),
        stats,
        checkpoint,
        durable,
        retry_exhausted,
    );
    stats.recovered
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
