use super::*;

pub(super) const RECOVERY_WINDOW: Duration = Duration::from_secs(24 * 3600);

#[derive(Default)]
pub(super) struct Phase1ChannelOutcome {
    pub(super) recovered: usize,
    pub(super) recent: Option<Vec<serenity::Message>>,
    pub(super) consumed_retry: Option<CatchUpRetryState>,
    pub(super) retained: Option<RetainedBarrier>,
    pub(super) fully_read: bool,
}

pub(super) async fn scan_channel<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    candidate: &CatchUpChannelCandidate,
    bots: &SweepBotIds,
    requests: &mut usize,
) -> Phase1ChannelOutcome {
    let CatchUpDeps {
        shared,
        provider,
        retry_checkpoints,
        pending_retry_channels,
        ..
    } = context.deps;
    let channel_id = candidate.channel_id;
    let Some(mut channel_scan) = try_channel_scan(
        shared,
        channel_id,
        retry_checkpoints.get(&channel_id).copied(),
    ) else {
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
    let retry_checkpoint = retry_state.map(|state| state.checkpoint);
    let stored = scan_progress::read_with_origin(channel_id);
    let progress = stored.map(|(after, _)| after);
    let fetch_mode = catch_up_fetch_mode_for_scan(progress, retry_checkpoint);
    let scan_checkpoint = fetch_mode.checkpoint();

    let binding = context
        .deps
        .api
        .resolve_runtime_channel_binding_status(provider, channel_id)
        .await;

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
    let after = scan_checkpoint
        .or_else(|| (recovery_after == Some(0)).then(|| channel_id.get().saturating_sub(1).max(1)));
    let retry_unlisted = |checkpoint: Option<u64>| {
        if context.deps.boot.is_some() && context.deps.announced(channel_id).is_none() {
            arm_catch_up_retry_preserving_prior(
                shared,
                channel_id,
                checkpoint.unwrap_or_else(|| recent_window_cursor(context, channel_id)),
                None,
                context.deps.clock,
            );
        }
    };
    let failed = || {
        if let Some(retry_state) = retry_state {
            rearm_catch_up_retry_after_fetch_failure(shared, channel_id, retry_state);
        } else {
            retry_unlisted(after);
        }
        Phase1ChannelOutcome::default()
    };
    match binding {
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
            retire_unowned_candidate(shared, provider, candidate, channel_scan);
            return Phase1ChannelOutcome::default();
        }
        RuntimeChannelBindingStatus::Unknown => return failed(),
    }
    let mut incomplete = false;
    let messages = match fetch_messages(
        context,
        channel_id,
        after,
        retry_state.is_some(),
        &mut incomplete,
        requests,
    )
    .await
    {
        Ok(messages) => messages,
        Err(error) if error.deleted => {
            scan_progress::remove_deleted_channel(channel_id);
            retire_unowned_candidate(shared, provider, candidate, channel_scan);
            return Phase1ChannelOutcome::default();
        }
        Err(error) => {
            tracing::warn!(target: "agentdesk::services::discord::catch_up", "catch-up: failed to fetch messages for channel {channel_id}: {error}");
            return failed();
        }
    };
    if messages.is_empty() {
        return Phase1ChannelOutcome {
            fully_read: retry_state.is_none(),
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
        channel_scan.rearm_after_receipt_failure(|progress| {
            let read_through = scan_checkpoint.max(progress);
            let newest = messages.last()?.id.get();
            if read_through.is_some_and(|after| newest <= after) {
                return None;
            }
            let from = read_through.unwrap_or_else(|| messages[0].id.get() - 1);
            let mut state = retry_state
                .unwrap_or_else(|| CatchUpRetryState::new_at(from, context.scan_instant));
            state.checkpoint = state.checkpoint.max(from);
            Some(state)
        });
        return Phase1ChannelOutcome::default();
    };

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
        ..
    } = progress;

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
    if incomplete && retained.is_none() {
        retry_unlisted(frontier.newest().or(after));
    }
    if actionable_too_old_count > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!(target: "agentdesk::services::discord::catch_up",
            channel_id = channel_id.get(),
            too_old = actionable_too_old_count,
            "  [{ts}] ⚠ catch-up: dropped too-old message(s)"
        );
    }
    Phase1ChannelOutcome {
        recovered: stats.recovered,
        retained,
        consumed_retry: retry_state,
        fully_read: false,
        recent: (matches!(fetch_mode, CatchUpFetchMode::Recent) && !incomplete).then(|| {
            messages
                .into_iter()
                .rev()
                .take(usize::from(phase2_sweep::RECENT_LIMIT))
                .collect()
        }),
    }
}

fn recent_window_cursor<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    channel_id: ChannelId,
) -> u64 {
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let reference = tenure_gate::credited_reference(
        context.deps.shared,
        context.scan_wall_time,
        channel_id.created_at(),
    );
    let start = reference - context.max_age - chrono::Duration::seconds(1);
    let millis = u64::try_from(start.timestamp_millis() - DISCORD_EPOCH_MS).unwrap_or(0);
    (millis << 22).max(1)
}

async fn fetch_messages<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    channel_id: ChannelId,
    after: Option<u64>,
    retry: bool,
    incomplete: &mut bool,
    requests: &mut usize,
) -> Result<Vec<serenity::Message>, api::FetchError> {
    use api::CatchUpFetchCursor::{After, Before};

    let mut fetch = |query| {
        *requests += 1;
        context.deps.api.fetch_messages(channel_id, query)
    };
    let request = CatchUpFetchRequest::new(CATCH_UP_FETCH_LIMIT);
    let mut query = after.map_or(request, |id| request.after(id));
    let mut messages = Vec::new();
    for page in 1..=CATCH_UP_RECENT_MAX_PAGES {
        if page > 1 {
            context.deps.clock.scan_gap(catch_up_scan_pace()).await;
        }
        let mut batch = fetch(query).await?;
        if retry {
            messages = held_range::complete(fetch, batch).await?;
            break;
        }
        if batch.is_empty() {
            break;
        }
        let full = batch.len() >= usize::from(CATCH_UP_FETCH_LIMIT);
        batch.retain(|message| match query.cursor {
            Some(After(id)) => message.id.get() > id,
            Some(Before(id)) => message.id.get() < id,
            None => true,
        });
        let ids = batch.iter().map(|message| message.id);
        let forward = matches!(query.cursor, Some(After(_)));
        let Some(edge) = (if forward { ids.max() } else { ids.min() }) else {
            return Err("catch-up pagination cursor did not advance"
                .to_owned()
                .into());
        };
        if forward {
            messages.extend(batch);
            if !full {
                break;
            }
            query = request.after(edge.get());
            if page == CATCH_UP_RECENT_MAX_PAGES {
                *incomplete = true;
            }
            continue;
        }
        let created = *edge.created_at();
        let reference =
            tenure_gate::credited_reference(context.deps.shared, context.scan_wall_time, created);
        let age = reference.signed_duration_since(created).num_seconds();
        match recent_page_decision(page + 1, Some(age), context.max_age.as_secs() as i64) {
            RecentPageDecision::Complete => {
                messages.extend(batch);
                break;
            }
            RecentPageDecision::FetchOlder if !full => {
                messages.extend(batch);
                query = request.before(edge.get());
            }
            _ => {
                messages.clear();
                query = request.after(recent_window_cursor(context, channel_id));
            }
        }
    }
    messages.sort_by_key(|msg| msg.id.get());
    Ok(messages)
}
