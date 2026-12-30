use super::retry_state::rebase_retry_to_scan_progress;
use super::*;

pub(super) const RECOVERY_WINDOW: Duration = Duration::from_secs(24 * 3600);

#[derive(Default)]
pub(super) struct Phase1ChannelOutcome {
    pub(super) recovered: usize,
    pub(super) recent: Option<Vec<serenity::Message>>,
}

pub(super) async fn scan_channel<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    candidate: &CatchUpChannelCandidate,
    state: &mut SweepState,
    binding: &mut Option<RuntimeChannelBindingStatus>,
    bots: &SweepBotIds,
) -> Phase1ChannelOutcome {
    let CatchUpDeps {
        shared,
        provider,
        retry_checkpoints,
        pending_retry_channels,
        ..
    } = context.deps;
    let SweepState {
        consumed_retry_states_this_cycle,
        incomplete_recent_channels,
        ttl_retired_channels,
        open_barriers,
        phase1_read_through,
        fully_read_channels,
        ..
    } = state;
    let channel_id = candidate.channel_id;
    let Some(mut channel_scan) = try_channel_scan(
        shared,
        channel_id,
        retry_checkpoints.get(&channel_id).copied(),
    ) else {
        incomplete_recent_channels.insert(channel_id);
        return Phase1ChannelOutcome::default();
    };
    let retry_state = match consume_catch_up_retry_state_for_scan(
        shared,
        channel_id,
        retry_checkpoints,
        pending_retry_channels,
    ) {
        CatchUpRetryScanDecision::Proceed(retry_state) => retry_state,
        CatchUpRetryScanDecision::SkipConsumed => return Phase1ChannelOutcome::default(),
    };
    if let Some(state) = retry_state {
        consumed_retry_states_this_cycle.insert(channel_id, state);
    }
    let retry_checkpoint = retry_state.map(|state| state.checkpoint);
    let stored = scan_progress::read_with_origin(provider, channel_id);
    let progress = stored.map(|(after, _)| after);
    let fetch_mode = catch_up_fetch_mode_for_scan(progress, retry_checkpoint);
    let scan_checkpoint = fetch_mode.checkpoint();

    let failed = |incomplete: &mut HashSet<ChannelId>| {
        if matches!(fetch_mode, CatchUpFetchMode::Recent)
            || retry_state.is_some_and(|state| state.is_exhausted_hold())
        {
            incomplete.insert(channel_id);
        }
        if let Some(retry_state) = retry_state {
            rearm_catch_up_retry_after_fetch_failure(shared, channel_id, retry_state);
        }
        Phase1ChannelOutcome::default()
    };
    match resolve_scan_binding(context, channel_id, binding).await {
        RuntimeChannelBindingStatus::Owned => {}
        RuntimeChannelBindingStatus::Unowned => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!(target: "agentdesk::services::discord::catch_up",
                "  [{ts}] ⏭ catch-up: dropping stale checkpoint for unowned channel {} ({})",
                channel_id,
                candidate
                    .checkpoint_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "no checkpoint".to_string())
            );
            state.retire(context, candidate, channel_scan);
            return Phase1ChannelOutcome::default();
        }
        RuntimeChannelBindingStatus::Unknown => return failed(incomplete_recent_channels),
    }

    let recovery_after = if matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        || (provider == &ProviderKind::Antigravity
            && o_threads::agy_parent(channel_id.get()).is_some())
    {
        use scan_progress::Origin::{ExplicitDiscard, ObservedFrontier};
        match stored {
            Some((after, ObservedFrontier | ExplicitDiscard)) => Some(after),
            _ => {
                let created = candidate
                    .thread_created_at
                    .or_else(|| {
                        crate::services::tui_o::cutover::with_boot_channels(|boot| {
                            boot.and_then(|boot| boot.agy_thread_created_at(channel_id.get()))
                        })
                    })
                    .unwrap_or_else(|| channel_id.created_at());
                (context.scan_wall_time.signed_duration_since(created)
                    <= chrono::Duration::seconds(RECOVERY_WINDOW.as_secs() as i64))
                .then_some(progress.unwrap_or(0))
            }
        }
    } else {
        None
    };
    let max_age = if recovery_after == Some(0) {
        RECOVERY_WINDOW
    } else {
        context.max_age
    };
    let messages = match fetch_messages(
        context,
        channel_id,
        fetch_mode,
        max_age,
        retry_state.is_some(),
        incomplete_recent_channels,
    )
    .await
    {
        Ok(messages) => messages,
        Err(error) if error.deleted => {
            state.retire(context, candidate, channel_scan);
            return Phase1ChannelOutcome::default();
        }
        Err(error) => {
            tracing::warn!(target: "agentdesk::services::discord::catch_up", "catch-up: failed to fetch messages for channel {channel_id}: {error}");
            return failed(incomplete_recent_channels);
        }
    };
    if messages.is_empty() {
        if retry_state.is_none() {
            fully_read_channels.insert(channel_id);
        }
        return Phase1ChannelOutcome {
            recent: matches!(fetch_mode, CatchUpFetchMode::Recent).then_some(messages),
            ..Phase1ChannelOutcome::default()
        };
    }
    let Some(shared_delivered_ids) = settled_ledger_consult::shared_delivered_ids(
        shared.pg_pool.as_ref(),
        channel_id,
        &messages,
        "phase1",
    )
    .await
    else {
        incomplete_recent_channels.insert(channel_id);
        channel_scan.rearm_after_receipt_failure(provider, |progress| {
            let read_through = scan_checkpoint.max(progress);
            let newest = messages.last()?.id.get();
            if read_through.is_some_and(|after| newest <= after) {
                return None;
            }
            let from = read_through.unwrap_or_else(|| messages[0].id.get() - 1);
            let state = retry_state
                .unwrap_or_else(|| CatchUpRetryState::new_at(from, context.scan_instant));
            Some(rebase_retry_to_scan_progress(state, from))
        });
        return Phase1ChannelOutcome::default();
    };
    if let Some(newest) = messages.last() {
        phase1_read_through.insert(channel_id, newest.id.get());
    }

    let mut progress = recovery::Scan {
        scan_checkpoint,
        recovery_after,
        stats: CatchUpScanStats {
            returned: messages.len(),
            ..Default::default()
        },
        ..Default::default()
    };
    let retry_state = recovery::recover_messages(
        context,
        channel_id,
        &mut channel_scan,
        bots,
        recovery::History {
            scanned: &messages,
            delivered: shared_delivered_ids,
            consumed_retry: retry_state,
        },
        messages.iter(),
        &mut progress,
    )
    .await;
    let recovery::Scan {
        frontier,
        retry_exhausted,
        stats,
        actionable_too_old_count,
        ttl_retired,
        ..
    } = progress;
    if ttl_retired {
        ttl_retired_channels.insert(channel_id);
    }

    let ts = chrono::Local::now().format("%H:%M:%S");
    if stats.recovered > 0 {
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 CATCH-UP: recovered {} message(s) for channel {} \
             (returned={} self={} dup={} too_old={} settled={} empty={} not_allowed={} system={})",
            stats.recovered,
            channel_id,
            stats.returned,
            stats.self_authored,
            stats.duplicate,
            stats.too_old,
            stats.settled,
            stats.empty,
            stats.not_allowed,
            stats.system_kind,
        );
    } else {
        tracing::info!(target: "agentdesk::services::discord::catch_up",
            "  [{ts}] 🔍 catch-up scan: channel={} returned={} bot={} dup={} \
             too_old={} settled={} empty={} not_allowed={} system={} recovered=0",
            channel_id,
            stats.returned,
            stats.self_authored,
            stats.duplicate,
            stats.too_old,
            stats.settled,
            stats.empty,
            stats.not_allowed,
            stats.system_kind,
        );
    }

    let retained = frontier.retained_barrier(scan_checkpoint, retry_exhausted);
    if let Some(newest) = frontier.newest() {
        scan_progress::advance(
            provider,
            channel_id,
            newest,
            scan_progress::Origin::ObservedFrontier,
        );
    } else if matches!(fetch_mode, CatchUpFetchMode::Recent)
        && let Some(oldest) = messages.iter().map(|message| message.id.get()).min()
    {
        scan_progress::advance(
            provider,
            channel_id,
            oldest.saturating_sub(1),
            scan_progress::Origin::RecentLowerBound,
        );
    }
    if let Some(newest) = frontier.newest() {
        advance_last_message_checkpoint(shared, provider, channel_id, MessageId::new(newest));
        if retry_checkpoint.is_some()
            && shared
                .catch_up_retry_pending
                .get(&channel_id)
                .is_none_or(|state| state.is_exhausted_hold())
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            let outcome = match retained {
                Some(retained) if retained.exhausted => {
                    format!("exhausted at barrier {}", retained.barrier)
                }
                Some(retained) => format!("retained at barrier {}", retained.barrier),
                None => "completed".to_owned(),
            };
            tracing::info!(target: "agentdesk::services::discord::catch_up",
                "  [{ts}] 🔁 catch-up: retry {outcome} for channel {} at checkpoint {}",
                channel_id,
                newest
            );
        }
    }

    channel_scan.settled(frontier.newest());
    finish_hold_scan(shared, channel_id, retry_state, frontier.newest(), retained);
    if actionable_too_old_count > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(target: "agentdesk::services::discord::catch_up",
            channel_id = channel_id.get(),
            too_old = actionable_too_old_count,
            "  [{ts}] ⚠ catch-up: dropped too-old message(s)"
        );
    }
    if let Some(retained) = retained {
        open_barriers.insert(channel_id, retained);
    }
    Phase1ChannelOutcome {
        recovered: stats.recovered,
        recent: matches!(fetch_mode, CatchUpFetchMode::Recent).then(|| {
            messages
                .into_iter()
                .rev()
                .take(usize::from(phase2_sweep::RECENT_LIMIT))
                .collect()
        }),
    }
}

async fn fetch_messages<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    channel_id: ChannelId,
    fetch_mode: CatchUpFetchMode,
    max_age: Duration,
    retry: bool,
    incomplete_recent_channels: &mut HashSet<ChannelId>,
) -> Result<Vec<serenity::Message>, api::FetchError> {
    let api = context.deps.api;
    let shared = context.deps.shared;
    let scan_wall_time = context.scan_wall_time;
    let mut request = CatchUpFetchRequest::new(CATCH_UP_FETCH_LIMIT);
    if let CatchUpFetchMode::After(last_id) = fetch_mode {
        request = request.after(last_id);
    }
    let mut messages = api.fetch_messages(channel_id, request).await?;
    if matches!(fetch_mode, CatchUpFetchMode::After(_)) && retry {
        messages = held_range::complete(api, channel_id, messages)
            .await
            .inspect_err(|_| {
                incomplete_recent_channels.insert(channel_id);
            })?;
    }

    if matches!(fetch_mode, CatchUpFetchMode::Recent) {
        let mut pages_fetched: u8 = 1;
        loop {
            let Some(oldest) = messages.iter().min_by_key(|msg| msg.id.get()) else {
                break;
            };
            let oldest_id = oldest.id;
            let oldest_at = *oldest_id.created_at();
            let oldest_age_secs =
                tenure_gate::credited_reference(shared, scan_wall_time, oldest_at)
                    .signed_duration_since(oldest_at)
                    .num_seconds();
            match recent_page_decision(
                pages_fetched,
                Some(oldest_age_secs),
                max_age.as_secs() as i64,
            ) {
                RecentPageDecision::Complete => break,
                RecentPageDecision::IncompleteBudget => {
                    return Err(
                        "Recent pagination budget exhausted; preserving the unbounded gap"
                            .to_owned()
                            .into(),
                    );
                }
                RecentPageDecision::FetchOlder => {}
            }
            context.deps.clock.scan_gap(catch_up_scan_pace()).await;
            let older_request =
                CatchUpFetchRequest::new(CATCH_UP_FETCH_LIMIT).before(oldest_id.get());
            let mut older = api.fetch_messages(channel_id, older_request).await?;
            if older.is_empty() {
                break;
            }
            older.retain(|message| message.id.get() < oldest_id.get());
            if older.is_empty() {
                return Err(
                    "Recent pagination cursor did not advance; preserving the unbounded gap"
                        .to_owned()
                        .into(),
                );
            }
            pages_fetched += 1;
            messages.extend(older);
        }
    }
    messages.sort_by_key(|msg| msg.id.get());
    Ok(messages)
}
