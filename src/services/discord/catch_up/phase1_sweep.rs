use std::ops::ControlFlow;

use super::retry_state::rebase_retry_to_scan_progress;
use super::*;

pub(super) const RECOVERY_WINDOW: Duration = Duration::from_secs(24 * 3600);

#[derive(Default)]
pub(super) struct Phase1ChannelOutcome {
    pub(super) recovered: usize,
    pub(super) recent: Option<Vec<serenity::Message>>,
}

// Run the checkpoint phase before the unanswered-message phase shares its retry state.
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
        unowned_channels,
        incomplete_recent_channels,
        ttl_retired_channels,
        open_barriers,
        phase1_read_through,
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
            retire_unowned_candidate(shared, provider, candidate, channel_scan);
            consumed_retry_states_this_cycle.remove(&channel_id);
            unowned_channels.insert(channel_id);
            return Phase1ChannelOutcome::default();
        }
        RuntimeChannelBindingStatus::Unknown => {
            if matches!(fetch_mode, CatchUpFetchMode::Recent)
                || retry_state.is_some_and(|state| state.is_exhausted_hold())
            {
                incomplete_recent_channels.insert(channel_id);
            }
            if let Some(retry_state) = retry_state {
                rearm_catch_up_retry_after_fetch_failure(shared, channel_id, retry_state);
            }
            return Phase1ChannelOutcome::default();
        }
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
                (context.scan_wall_time.signed_duration_since(*created)
                    <= chrono::Duration::seconds(RECOVERY_WINDOW.as_secs() as i64))
                .then_some(progress.unwrap_or(0))
            }
        }
    } else {
        None
    };
    let messages = fetch_messages(
        context,
        candidate,
        fetch_mode,
        if recovery_after == Some(0) {
            RECOVERY_WINDOW
        } else {
            context.max_age
        },
        retry_state,
        incomplete_recent_channels,
    )
    .await;
    // An O receipt can become publishable after the last Discord message was scanned.
    #[cfg(unix)]
    super::super::outbound::completed_turn_ledger::o_pending::project(
        shared,
        provider,
        channel_id.get(),
    )
    .await;
    let ControlFlow::Continue(messages) = messages else {
        return Phase1ChannelOutcome::default();
    };
    if messages.is_empty() {
        return Phase1ChannelOutcome {
            recent: Some(messages),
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
    // Phase 1's barrier and retry own every id it read, so phase 2 must not retry them.
    if let Some(newest) = messages.last() {
        phase1_read_through.insert(channel_id, newest.id.get());
    }

    let mut progress = recovery::Checkpoint {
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
        recovery::Phase::Checkpoint(&mut progress),
    )
    .await;
    let recovery::Checkpoint {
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

    // Persist the contiguous settled frontier even when a retry is pending.
    // The current cap/defer item was deliberately not folded in, so this
    // retires permanent skips without crossing work that still needs retry.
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
            scan_channel(context, candidate, state, &mut None, &bots).await;
        }
    }
}

// Fetch a complete channel range while returning the caller's channel-skip decision.
async fn fetch_messages<A: CatchUpDiscordApi + ?Sized>(
    context: &SweepContext<'_, A>,
    candidate: &CatchUpChannelCandidate,
    fetch_mode: CatchUpFetchMode,
    max_age: Duration,
    retry_state: Option<CatchUpRetryState>,
    incomplete_recent_channels: &mut HashSet<ChannelId>,
) -> ControlFlow<(), Vec<serenity::Message>> {
    let api = context.deps.api;
    let shared = context.deps.shared;
    let provider = context.deps.provider;
    let scan_wall_time = context.scan_wall_time;
    let channel_id = candidate.channel_id;
    // Fetch messages after the saved cursor when one exists. Configured
    // channels can legitimately have no last_message checkpoint yet (for
    // example after `/clear` or stale-checkpoint pruning), so fall back to a
    // bounded recent-message scan instead of silently skipping the channel.
    // #1227: limit was 10 — channels with bursty bot activity (streaming
    // replies + many short turns) routinely fill that window with bot
    // messages, pushing user messages outside the page. Discord applies
    // `limit` BEFORE author filtering; 50 keeps the single-page contract with
    // headroom for the realistic
    // bot:user ratio. Discord per-channel rate limit (5 req / 5 sec)
    // has plenty of margin for this 5x cost.
    let mut request = CatchUpFetchRequest::new(CATCH_UP_FETCH_LIMIT);
    if let CatchUpFetchMode::After(last_id) = fetch_mode {
        request = request.after(last_id);
    }
    let mut messages = match api.fetch_messages(channel_id, request).await {
        Ok(msgs) => msgs,
        Err(e) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(target: "agentdesk::services::discord::catch_up",
                "  [{ts}] ⚠ catch-up: failed to fetch messages for channel {channel_id}: {e}"
            );
            // A failed first page leaves the Recent or held range unproven.
            // Phase 2 must not replace that gap with a newer last-20 frontier.
            if matches!(fetch_mode, CatchUpFetchMode::Recent)
                || retry_state.is_some_and(|state| state.is_exhausted_hold())
            {
                incomplete_recent_channels.insert(channel_id);
            }
            // #429: permanent errors — remove checkpoint to avoid retrying every restart
            if e.contains("Missing Access") || e.contains("Unknown Channel") {
                scan_progress::remove(provider, channel_id);
                if let Some(path) = candidate.checkpoint_path.as_ref() {
                    let _ = fs::remove_file(path);
                }
            } else if let Some(retry_state) = retry_state {
                rearm_catch_up_retry_after_fetch_failure(shared, channel_id, retry_state);
            }
            return ControlFlow::Break(());
        }
    };

    // Membership barriers keep their retry anchor, but must not hide later pages.
    if matches!(fetch_mode, CatchUpFetchMode::After(_)) && retry_state.is_some() {
        messages = match held_range::complete(api, channel_id, messages).await {
            Ok(messages) => messages,
            Err(error) => {
                incomplete_recent_channels.insert(channel_id);
                if let Some(retry_state) = retry_state {
                    rearm_catch_up_retry_after_fetch_failure(shared, channel_id, retry_state);
                }
                tracing::warn!(target: "agentdesk::services::discord::catch_up",%channel_id, %error, "catch-up: held range unread; preserving hold");
                return ControlFlow::Break(());
            }
        };
    }

    // #3668 F3: `Recent` mode (no checkpoint) has no lower bound, so a single
    // newest-first page can be fully consumed by newer bot/system noise and
    // bury an age-window-eligible user message past page 1. Page backward
    // with `.before(oldest)` up to `CATCH_UP_RECENT_MAX_PAGES`, stopping as
    // soon as a page's oldest message exceeds the age window. Fresh `After`
    // scans keep one page; retries finish the finite snapshot above.
    let mut fetch_completeness = CatchUpFetchCompleteness::Complete;
    if matches!(fetch_mode, CatchUpFetchMode::Recent) {
        let mut pages_fetched: u8 = 1;
        loop {
            // The oldest message currently held is the smallest id (Discord
            // returns newest-first; ids are time-ordered snowflakes).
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
                    fetch_completeness = CatchUpFetchCompleteness::Incomplete;
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(target: "agentdesk::services::discord::catch_up",
                        "  [{ts}] ⚠ catch-up: Recent pagination budget exhausted for channel {channel_id}; preserving the unbounded gap"
                    );
                    break;
                }
                RecentPageDecision::FetchOlder => {}
            }
            if should_pace_before_scan(true) {
                catch_up_scan_pace_gap().await;
            }
            let older_request =
                CatchUpFetchRequest::new(CATCH_UP_FETCH_LIMIT).before(oldest_id.get());
            match api.fetch_messages(channel_id, older_request).await {
                Ok(mut older) if !older.is_empty() => {
                    // A non-advancing/overlapping REST page is not proof that
                    // the unbounded Recent gap is complete. Keep only ids
                    // below the requested cursor and retry on a later sweep
                    // if the cursor did not move at all.
                    older.retain(|message| message.id.get() < oldest_id.get());
                    if older.is_empty() {
                        fetch_completeness = CatchUpFetchCompleteness::Incomplete;
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::warn!(target: "agentdesk::services::discord::catch_up",
                            "  [{ts}] ⚠ catch-up: Recent pagination cursor did not advance for channel {channel_id}; preserving the unbounded gap"
                        );
                        break;
                    }
                    pages_fetched += 1;
                    messages.extend(older);
                }
                Ok(_) => break, // no older messages → done
                Err(e) => {
                    fetch_completeness = CatchUpFetchCompleteness::Incomplete;
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(target: "agentdesk::services::discord::catch_up",
                        "  [{ts}] ⚠ catch-up: backward page fetch failed for channel {channel_id}: {e}"
                    );
                    break;
                }
            }
        }
    }

    // A partial newest-first Recent prefix is not contiguous with the
    // unknown lower bound. Processing it could durably checkpoint terminal
    // noise past an unseen recoverable message, so leave the whole batch to
    // the periodic Recent backstop instead.
    if fetch_completeness == CatchUpFetchCompleteness::Incomplete {
        incomplete_recent_channels.insert(channel_id);
        return ControlFlow::Break(());
    }

    if messages.is_empty() && !matches!(fetch_mode, CatchUpFetchMode::Recent) {
        return ControlFlow::Break(());
    }
    messages.sort_by_key(|msg| msg.id.get());
    ControlFlow::Continue(messages)
}
