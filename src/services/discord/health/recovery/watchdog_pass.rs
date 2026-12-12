use super::*;

use super::super::tick_mailboxes::{TickMailboxes, WatcherRead};

#[cfg(unix)]
mod completed_idle;

pub(super) fn stop_hard_stop_cleanup_watcher_if_current(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    pinned_tmux_session_name: Option<&str>,
) -> bool {
    let Some(pinned_tmux_session_name) = pinned_tmux_session_name else {
        tracing::info!(
            target: "agentdesk::services::discord::health::recovery",
            channel_id = channel_id.get(),
            "STALL-WATCHDOG: skipped hard-stop watcher cleanup because pinned tmux session is missing"
        );
        return false;
    };

    let guard = discord::lock_tmux_watcher_registry();
    let current_tmux_session_name = shared
        .tmux_watchers
        .channel_binding(&channel_id)
        .map(|binding| binding.tmux_session_name);
    if current_tmux_session_name.as_deref() != Some(pinned_tmux_session_name) {
        tracing::info!(
            target: "agentdesk::services::discord::health::recovery",
            channel_id = channel_id.get(),
            pinned_tmux_session = pinned_tmux_session_name,
            current_tmux_session = current_tmux_session_name.as_deref(),
            "STALL-WATCHDOG: skipped hard-stop watcher cleanup because channel watcher identity changed"
        );
        return false;
    }
    let Some((_, watcher)) = shared.tmux_watchers.remove_locked(&guard, &channel_id) else {
        return false;
    };
    watcher.cancel.store(true, Ordering::Relaxed);
    true
}

use super::super::transcript_binding_stall::{self as binding_stall, TranscriptBindingStall};

/// The liveness deferral last logged per channel; a continuing deferral logs once.
static DEFERRALS: std::sync::LazyLock<binding_stall::TransitionLog> =
    std::sync::LazyLock::new(binding_stall::TransitionLog::default);

/// An O verdict that blames delivery pages once per turn with its reason; nothing is cleaned.
async fn page_o_stall(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot: &WatcherStateSnapshot,
) {
    let delivery = [
        (
            TranscriptBindingStall::ODeliveryStalled,
            "O가 보낼 조각이 남았는데 몇 분째 전달 장부가 움직이지 않습니다",
        ),
        (
            TranscriptBindingStall::ODrainedTurnOpen,
            "O가 이 턴의 답을 다 보냈고 transcript도 멈췄는데 턴이 닫히지 않았습니다",
        ),
    ];
    let Some((_, why)) = delivery
        .iter()
        .find(|(stall, _)| stall.as_str() == snapshot.transcript_binding_stall)
    else {
        return;
    };
    // The turn the verdict judged, not the Legacy row, which may be left from an earlier turn.
    let mailbox = discord::mailbox_snapshot(shared, channel_id).await;
    let turn_age = binding_stall::turn_age_secs(&mailbox, snapshot.inflight_started_at.as_deref());
    let Some(age) = turn_age.filter(|age| *age >= STALL_WATCHDOG_THRESHOLD_SECS) else {
        return;
    };
    let inflight = discord::inflight::load_inflight_state(provider, channel_id.get());
    // A turn with no message id to name keeps the cooldown page.
    let Some(turn) = mailbox.active_user_message_id else {
        let inflight = inflight.as_ref();
        stall_alert::notify_suspected_stall_without_cleanup(shared, provider, channel_id, inflight)
            .await;
        return;
    };
    let page = (turn.get(), age, *why);
    stall_alert::notify_unclosed_o_turn(shared, provider, channel_id, inflight.as_ref(), page)
        .await;
}

/// Run a single stall-watchdog pass against one provider+SharedData.
///
/// Iterates every attached watcher and cleans channels whose snapshot satisfies
/// the watchdog predicates. Returns the number of channels cleaned this pass.
pub(crate) async fn run_stall_watchdog_pass(
    registry: &HealthRegistry,
    provider: &ProviderKind,
) -> usize {
    let now_unix_secs = chrono::Utc::now().timestamp();
    stall_liveness::gc_stall_watchdog_liveness_state(now_unix_secs);
    watcher_respawn::gc_watcher_absence_state(now_unix_secs);
    let recovering = live_agent_recovery::reconcile_provider(registry, provider).await;

    // Sweep every same-provider runtime; name-only lookup would miss later
    // bots, so keep the runtime that exposed each watcher.
    let runtimes = registry.all_shared_for_provider(provider).await;
    if runtimes.is_empty() {
        return 0;
    }
    // Every consumer of this tick reads the one enumeration; the next tick makes its own.
    let tick = TickMailboxes::enumerate(provider, runtimes).await;
    // A carried turn proven ended closes before any snapshot below reads it as open.
    super::carried_turn_close::run_carried_turn_close_pass(registry, provider).await;
    let mut candidate_channels: Vec<(ChannelId, Arc<SharedData>)> = Vec::new();
    let mut seen: std::collections::HashSet<ChannelId> = std::collections::HashSet::new();
    for runtime in tick.runtimes() {
        let runtime_channels: Vec<ChannelId> = runtime
            .tmux_watchers
            .iter()
            .filter_map(|entry| {
                runtime
                    .tmux_watchers
                    .owner_channel_for_tmux_session(entry.key())
            })
            .collect();
        for channel_id in runtime_channels {
            if seen.insert(channel_id) {
                candidate_channels.push((channel_id, runtime.clone()));
            }
        }
    }
    // #3410 P1-a: no early return on empty candidates; trailing retry/dead-man
    // are keyed on watcher absence, not live-watcher candidates.
    let mut cleaned = 0usize;
    for (channel_id, shared) in candidate_channels {
        // Use the selected runtime so same-provider multi-bot snapshots target
        // the bot that owns this watcher.
        let snapshot = match tick
            .watcher_state(registry, shared.clone(), channel_id)
            .await
        {
            WatcherRead::Observed(snapshot) => *snapshot,
            WatcherRead::Gone | WatcherRead::Unknown => continue,
        };
        // A successful takeover owns this tick; the snapshot is now stale.
        if recovering.contains(&channel_id.get())
            || live_agent_recovery::observe_and_execute(registry, &snapshot).await
        {
            continue;
        }
        let now_mono_secs = super::super::liveness_authority::monotonic_now_secs();
        let tick_inflight = discord::inflight::load_inflight_state(provider, channel_id.get());
        #[cfg(test)]
        let capture_assessment = super::super::liveness_authority::observe_and_publish_from_tick(
            provider,
            channel_id,
            &snapshot,
            tick_inflight.as_ref(),
            now_unix_secs,
            now_mono_secs,
        );
        #[cfg(not(test))]
        let capture_assessment = {
            // Keep the compatibility backfill performed by the load above.
            drop(tick_inflight);
            super::super::liveness_authority::observe_capture_coordinate(
                provider,
                channel_id,
                &snapshot,
                now_unix_secs,
                now_mono_secs,
            )
        };
        #[cfg(unix)]
        let completed_idle = completed_idle::clear(&shared, provider, channel_id, &snapshot).await;
        #[cfg(not(unix))]
        let completed_idle = None;
        if completed_idle == Some(true) {
            cleaned += 1;
            continue;
        }
        // #3668 F2: if JSONL still holds an unrelayed final answer after
        // `last_offset`, skip destructive watchdog branches this tick.
        if let Some(state) = discord::inflight::load_inflight_state(provider, channel_id.get())
            && watchdog_decisions::idle_tmux_repair_has_unrelayed_tail_answer(&state)
        {
            continue;
        }
        // O posts this channel's body: its ledger judges the turn, not the capture axis.
        let o_owned = binding_stall::o_owns(channel_id.get());
        let should_clean = !o_owned
            && stall_watchdog_should_force_clean(
                snapshot.attached,
                snapshot.desynced,
                capture_assessment.advancing,
                snapshot.inflight_terminal_delivery_committed,
                snapshot.inflight_started_at.as_deref(),
                now_unix_secs,
                STALL_WATCHDOG_THRESHOLD_SECS,
                registry.started_at_unix(),
            );
        let judgment_basis = stall_liveness::StallWatchdogJudgmentBasis::from_snapshot(
            &snapshot,
            now_unix_secs,
            registry.started_at_unix(),
        );
        let mut force_clean_inflight = None;
        let mut liveness_decision = None;
        if should_clean {
            force_clean_inflight =
                discord::inflight::load_inflight_state(provider, channel_id.get());
            let decision = stall_liveness::evaluate_stall_watchdog_liveness(
                provider,
                channel_id,
                &snapshot,
                force_clean_inflight.as_ref(),
                now_unix_secs,
                stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS,
                stall_liveness::STALL_WATCHDOG_MAX_LIVENESS_DEFERRALS,
            );
            let deferral = decision
                .should_defer()
                .then_some(("defer_for_liveness", None));
            let key = format!("{}:{}", provider.as_str(), channel_id.get());
            let logged = DEFERRALS.record(&key, deferral, tokio::time::Instant::now());
            if logged.warns() {
                stall_liveness::log_stall_watchdog_liveness_deferred(
                    provider,
                    channel_id,
                    &snapshot,
                    &judgment_basis,
                    &decision,
                    stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS,
                    STALL_WATCHDOG_THRESHOLD_SECS,
                );
            }
            liveness_decision = Some(decision);
        } else {
            let key = format!("{}:{}", provider.as_str(), channel_id.get());
            DEFERRALS.record(&key, None, tokio::time::Instant::now());
            stall_liveness::clear_stall_watchdog_liveness_state_if_healthy(
                provider, channel_id, &snapshot,
            );
        }
        if !should_clean {
            if o_owned {
                page_o_stall(&shared, provider, channel_id, &snapshot).await;
            }
            // Detection-only sibling probe for "completed-stale" inflight
            // leaks: bridge handed off cleanup to the watcher (or the watcher
            // delivered the response itself), but the inflight file persisted
            // past the staleness threshold even though the relay is healthy
            // and the mailbox has no active turn. This is the silent gap
            // behind the deadlock-manager 30/45/60-min alarm pattern. We do
            // NOT clean here — the live tmux session may be waiting for the
            // user's next message. Emitting the structured event lets the
            // external monitor and counters detect each occurrence so the
            // root cause can be isolated.
            if inflight_completed_stale_leak_detected(
                snapshot.attached,
                snapshot.desynced,
                snapshot.inflight_state_present,
                snapshot.mailbox_active_user_msg_id,
                snapshot.inflight_updated_at.as_deref(),
                snapshot.tmux_session_alive,
                now_unix_secs,
                STALL_WATCHDOG_THRESHOLD_SECS,
            ) {
                let leak_inflight =
                    discord::inflight::load_inflight_state(provider, channel_id.get());
                let leak_turn_id = leak_inflight
                    .as_ref()
                    .filter(|s| s.user_msg_id != 0)
                    .map(|s| format!("discord:{}:{}", s.channel_id, s.user_msg_id));
                let leak_dispatch_id = leak_inflight.as_ref().and_then(|s| s.dispatch_id.clone());
                let leak_session_key = leak_inflight.as_ref().and_then(|s| s.session_key.clone());
                // Only a genuinely unrelayed answer is a leak. A stale-but-
                // delivered turn — e.g. one whose answer went out as a bridge
                // fallback message, which advances response_sent_offset to len —
                // must NOT raise the leaked-answer alarm or trigger recovery.
                let has_unrelayed_answer = leak_inflight.as_ref().is_some_and(|s| {
                    leak_recovery_unrelayed_range(&s.full_response, s.response_sent_offset)
                        .is_some()
                });
                if !has_unrelayed_answer {
                    // #3629: a completed-stale row with no unrelayed answer is
                    // either a delivered-and-idle turn (committed → preserve) or
                    // a never-committed NO_REPLY/empty orphan (clean). We only
                    // reach here when the mailbox has NO active turn and the
                    // relay is healthy. Only a real, NON-ZERO user_msg_id is
                    // cleaned — zero-id rows are never auto-cleaned because they
                    // can be a live recovery/TUI-direct turn or a newer pinned
                    // zero-id turn (codex #3629 review). See
                    // `completed_stale_no_answer_orphan_should_clean`.
                    let terminal_committed = leak_inflight
                        .as_ref()
                        .is_some_and(|s| s.terminal_delivery_committed);
                    let this_turn_user_msg_id =
                        leak_inflight.as_ref().map(|s| s.user_msg_id).unwrap_or(0);
                    if completed_idle.is_none()
                        && completed_stale_no_answer_orphan_should_clean(
                            terminal_committed,
                            this_turn_user_msg_id,
                        )
                        && !leak_inflight
                            .as_ref()
                            .is_some_and(|s| s.terminal_receipt.is_some())
                    {
                        // Identity-guarded removal: a newer turn that has since
                        // written this channel's row yields UserMsgMismatch and
                        // is preserved; planned-restart / rebind-origin rows are
                        // skipped. We only ever delete THIS leaked turn's row.
                        let Ok(_recovery) =
                            discord::live_bridge::try_recovery(provider, channel_id.get())
                        else {
                            continue;
                        };
                        let clear_outcome = discord::inflight::clear_inflight_state_if_matches(
                            provider,
                            channel_id.get(),
                            this_turn_user_msg_id,
                        );
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::warn!(
                            target: "agentdesk::services::discord::health::recovery",
                            "  [{ts}] 🧹 #3629 cleaned NO_REPLY/empty orphan inflight on channel {} (provider={}, outcome={:?})",
                            channel_id,
                            provider.as_str(),
                            clear_outcome
                        );
                        crate::services::observability::emit_inflight_lifecycle_event(
                            provider.as_str(),
                            channel_id.get(),
                            leak_dispatch_id.as_deref(),
                            leak_session_key.as_deref(),
                            leak_turn_id.as_deref(),
                            "leak_cleaned_noreply_orphan",
                            serde_json::json!({
                                "guarded_clear_outcome": format!("{clear_outcome:?}"),
                                "inflight_started_at": snapshot.inflight_started_at,
                                "inflight_updated_at": snapshot.inflight_updated_at,
                                "tmux_session_alive": snapshot.tmux_session_alive,
                            }),
                        );
                    }
                    continue;
                }
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    target: "agentdesk::services::discord::health::recovery",
                    "  [{ts}] 🔎 inflight leak suspected on channel {} (provider={}): completed-stale + healthy watcher; emitting telemetry only",
                    channel_id,
                    provider.as_str()
                );
                crate::services::observability::emit_inflight_lifecycle_event(
                    provider.as_str(),
                    channel_id.get(),
                    leak_dispatch_id.as_deref(),
                    leak_session_key.as_deref(),
                    leak_turn_id.as_deref(),
                    "leak_detected_completed_stale",
                    serde_json::json!({
                        "inflight_started_at": snapshot.inflight_started_at,
                        "inflight_updated_at": snapshot.inflight_updated_at,
                        "tmux_session": snapshot.tmux_session,
                        "tmux_session_alive": snapshot.tmux_session_alive,
                        "watcher_attached": snapshot.attached,
                        "has_pending_queue": snapshot.has_pending_queue,
                        "full_response_len": leak_inflight
                            .as_ref()
                            .map(|s| s.full_response.len()),
                        "response_sent_offset": leak_inflight
                            .as_ref()
                            .map(|s| s.response_sent_offset),
                        "last_watcher_relayed_offset": leak_inflight
                            .as_ref()
                            .and_then(|s| s.last_watcher_relayed_offset),
                        "watcher_owns_live_relay": leak_inflight
                            .as_ref()
                            .map(|s| s.watcher_owns_live_relay),
                    }),
                );

                // #2860 delivery-lease consolidation: upgrade detection ->
                // recovery. Scoped to the watcher-delegated-but-never-relayed
                // signature and gated on a live-message probe, so it can never
                // double-deliver (see maybe_recover_completed_stale_leak). The
                // recovery re-loads its own fresh inflight state.
                maybe_recover_completed_stale_leak(registry, provider, &shared, channel_id).await;
            }
            continue;
        }
        // #4460: DO NOT force-terminate the active turn here. The old branch-4
        // "desynced force-clean" deleted inflight state, released the mailbox
        // cancel token, cancelled the watcher, and cleared the turn view. The
        // incident that motivated #4460 was later traced to relay-recovery
        // redrive rather than this branch, but the operator-requested hardening
        // remains: page the owner and leave every turn authority untouched.
        //
        // #4460 follow-up: the W0 shadow classifier deliberately labels a
        // desynced control plane as `control_plane_desync` even when producer
        // bytes are fresh, so `shadow_verdict == producer_live` was unreachable
        // in this branch. Use the authoritative production liveness decision
        // instead: fresh producer evidence suppresses the page, while no
        // evidence still pages. No case cleans.
        if !stall_alert::should_page_suspected_stall(liveness_decision.as_ref()) {
            continue;
        }
        stall_liveness::log_stall_watchdog_page_judgment(
            provider,
            channel_id,
            &snapshot,
            &judgment_basis,
            liveness_decision.as_ref(),
            stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS,
            STALL_WATCHDOG_THRESHOLD_SECS,
        );
        // #4460: not classified live — surface a rate-limited mention so the
        // owner can decide, but NEVER terminate/cancel/delete anything. The
        // turn (inflight state, mailbox token, watcher, turn view) is left
        // fully intact.
        stall_alert::notify_suspected_stall_without_cleanup(
            &shared,
            provider,
            channel_id,
            force_clean_inflight.as_ref(),
        )
        .await;
        continue;
    }
    // A cancelled watcher and a failed respawn both leave the channel out of the
    // watcher-derived candidate loop above, so neither is reachable from it.
    watcher_respawn::sweep_and_retry_absences(registry, provider, &tick, &seen, now_unix_secs)
        .await;
    cleaned + relay_auto_heal::run_producer_resume_pass(registry, provider, &tick).await
}

#[cfg(test)]
mod o_stall_tests;
#[cfg(all(test, unix))]
mod tick_tests;

#[cfg(all(test, unix))]
mod terminal_receipt_tests;
