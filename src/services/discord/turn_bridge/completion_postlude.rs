//! Completion projection, bookkeeping, and retry-preserving cleanup for a bridge attempt.

use std::sync::Arc;

use super::guards::{CompletionGuard, InflightCleanupGuard};
use super::memory_lifecycle::note_memento_context_from_turn;
use super::*;

mod channel_episode_scope;
mod channel_writeback;
mod contracts;
mod legacy_summary;
mod prelude_lifecycle;
#[cfg(unix)]
pub(in crate::services::discord) use channel_writeback::native_completion_scope;
pub(super) use contracts::{CompletionPostludeContext, CompletionPostludeState};

pub(super) async fn run_completion_postlude(
    ctx: CompletionPostludeContext,
    state: CompletionPostludeState,
) {
    let summary = legacy_summary::Completion::capture(&ctx, &state);
    let prelude_completed = prelude_lifecycle::completed(&state);
    let shared_owned = ctx.shared_owned;
    let gateway = ctx.gateway;
    let channel_id = ctx.channel_id;
    let provider = ctx.provider;
    let cancel_token = ctx.cancel_token;
    let user_msg_id = ctx.user_msg_id;
    let turn_id = ctx.turn_id;
    let request_owner_name = ctx.request_owner_name;
    let final_session_status = ctx.final_session_status;
    let status_panel_started_at = ctx.status_panel_started_at;
    let mut has_queued_turns = ctx.has_queued_turns;
    let defer_watcher_resume = ctx.defer_watcher_resume;
    let can_chain_locally = ctx.can_chain_locally;
    let single_message_panel_footer_mode = ctx.single_message_panel_footer_mode;
    let is_external_input_tui_direct = ctx.is_external_input_tui_direct;
    let context_window_tokens = ctx.context_window_tokens;
    let context_compact_percent = ctx.context_compact_percent;
    let turn_start = ctx.turn_start;

    let full_response = state.full_response;
    let user_text_owned = state.user_text_owned;
    let role_binding = state.role_binding;
    let adk_session_key = state.adk_session_key;
    let adk_session_name = state.adk_session_name;
    let adk_session_info = state.adk_session_info;
    let adk_cwd = state.adk_cwd;
    let dispatch_id = state.dispatch_id;
    let dispatch_kind = state.dispatch_kind;
    let new_session_id = state.new_session_id;
    let new_raw_provider_session_id = state.new_raw_provider_session_id;
    let status_panel_terminal_committed = state.status_panel_terminal_committed;
    let bridge_should_emit_completion = state.bridge_should_emit_completion;
    let current_msg_id = state.current_msg_id;
    let status_panel_msg_id = state.status_panel_msg_id;
    let mut last_status_panel_text = state.last_status_panel_text;
    let completion_footer_terminal_text = state.completion_footer_terminal_text;
    // A queued retry or busy requeue runs this same input again, so clearing here ends no execution.
    let input_runs_again = state.auto_retry.queued() || state.busy_requeue_outcome.is_some();
    let mut busy_requeue_outcome = state.busy_requeue_outcome;
    let spin_idx = state.spin_idx;
    let status_panel_generation = state.status_panel_generation;
    let preserve_inflight_for_cleanup_retry = state.preserve_inflight_for_cleanup_retry;
    let tmux_last_offset = state.tmux_last_offset;
    let watcher_delivery_pin = state.watcher_delivery_pin;
    let _watcher_owner_channel_id = state.watcher_owner_channel_id;
    let bridge_relay_delegated_to_watcher = state.bridge_relay_delegated_to_watcher;
    let is_prompt_too_long = state.is_prompt_too_long;
    let resume_failure_detected = state.resume_failure_detected;
    // A session the host guard kept on auto-retry keeps its provider session id.
    let resume_clears_session = resume_failure_detected && !state.auto_retry.kept_session();
    let recovery_retry = state.recovery_retry;
    let rx_disconnected = state.rx_disconnected;
    let tmux_handed_off = state.tmux_handed_off;
    let bridge_output_owner = state.bridge_output_owner;
    let terminal_delivery_committed = state.terminal_delivery_committed;
    // Synthetic actor release and row cleanup accept a retired legacy body as settled.
    let terminal_delivery_settled = terminal_delivery_committed || state.legacy_body_retired;
    let terminal_session_reset_required = state.terminal_session_reset_required;
    let mut transcript_events = state.transcript_events;
    let accumulated_input_tokens = state.accumulated_input_tokens;
    let accumulated_cache_create_tokens = state.accumulated_cache_create_tokens;
    let accumulated_cache_read_tokens = state.accumulated_cache_read_tokens;
    let accumulated_output_tokens = state.accumulated_output_tokens;
    let mut accumulated_memory_input_tokens = state.accumulated_memory_input_tokens;
    let mut accumulated_memory_output_tokens = state.accumulated_memory_output_tokens;
    let input_not_submitted = state.input_not_submitted;
    let transport_error = state.transport_error;
    let provider_failure = state.provider_failure;
    let api_friction_reports = state.api_friction_reports;
    let cancelled = state.cancelled;
    let restart_followup_pending = state.restart_followup_pending;
    let bridge_skip_holder_owns_inflight = state.bridge_skip_holder_owns_inflight;
    let mut completion_guard = state.completion_guard;
    let mut inflight_guard = state.inflight_guard;
    let mut inflight_state = state.inflight_state;

    let ownership = channel_episode_scope::ChannelEpisodeProbe::new(
        &shared_owned,
        channel_id,
        &provider,
        &inflight_state,
        &cancel_token,
    )
    .requiring_captured_actor(is_external_input_tui_direct);
    let completion_r0 = ownership.read("completion_r0").await;
    let mut status_panel_completion_committed = true;
    if status_panel_terminal_committed && bridge_should_emit_completion {
        // Exact usage also feeds the summary when no panel is rendered.
        // Missing usage is not filled from an earlier turn.
        if completion_r0.permits_channel_effects() {
            let context_provider_session_id = new_raw_provider_session_id
                .as_deref()
                .or(new_session_id.as_deref())
                .or(inflight_state.session_id.as_deref());
            let accumulated_usage = TurnTokenUsage {
                input_tokens: accumulated_input_tokens,
                cache_create_tokens: accumulated_cache_create_tokens,
                cache_read_tokens: accumulated_cache_read_tokens,
                output_tokens: accumulated_output_tokens,
            };
            if let Some(usage) = resolve_exact_completion_usage(
                &inflight_state,
                context_provider_session_id,
                accumulated_usage,
            ) {
                shared_owned
                    .ui
                    .placeholder_live_events
                    .set_context_panel_usage(
                        channel_id,
                        context_provider_session_id,
                        usage.input_tokens,
                        usage.cache_create_tokens,
                        usage.cache_read_tokens,
                        context_window_tokens,
                        context_compact_percent,
                    );
            }
        }
        let indicator =
            super::super::single_message_panel::single_message_panel_spinner_frame(spin_idx);
        let (terminal_projection_settled, committed) =
            followup_requeue::TerminalProjectionSettled::after(summary.complete(
                complete_bridge_terminal_footer_or_status_panel(
                    shared_owned.as_ref(),
                    gateway.as_ref(),
                    channel_id,
                    current_msg_id,
                    user_msg_id,
                    status_panel_msg_id,
                    &provider,
                    status_panel_started_at,
                    &mut last_status_panel_text,
                    single_message_panel_footer_mode,
                    is_external_input_tui_direct, // #3959: suppress mirror chrome footer
                    completion_footer_terminal_text.as_deref(),
                    indicator,
                    status_panel_generation, // #3805 P2: prove this turn's panel epoch
                    inflight_state.tmux_session_name.as_deref(),
                    completion_r0.permits_channel_effects(),
                    provider_failure,
                ),
                async {
                    ownership
                        .read("completion_summary")
                        .await
                        .permits_channel_effects()
                },
            ))
            .await;
        status_panel_completion_committed = committed;
        terminal_projection_settled.release_completion_admission(
            &completion_guard,
            busy_requeue_outcome.take(),
            &shared_owned,
            &provider,
            channel_id,
            "claude_tui_followup_requeue_after_completion_postlude_projection",
        );
    } else {
        // No terminal projection is needed, so entry to this branch is itself
        // the settled boundary consumed by both queue-admission paths.
        let (terminal_projection_settled, ()) =
            followup_requeue::TerminalProjectionSettled::after(async {}).await;
        terminal_projection_settled.release_completion_admission(
            &completion_guard,
            busy_requeue_outcome.take(),
            &shared_owned,
            &provider,
            channel_id,
            "claude_tui_followup_requeue_after_completion_postlude_projection",
        );
    }

    has_queued_turns = ownership
        .finalize_synthetic_actor(
            &shared_owned,
            &inflight_state,
            cancelled,
            terminal_delivery_settled && status_panel_completion_committed,
            has_queued_turns,
        )
        .await;

    let completion_r1 = ownership.read("completion_r1").await;
    let not_submitted_status = input_not_submitted
        && !cancelled
        && inflight_state
            .turn_nonce
            .as_deref()
            .is_some_and(|nonce| !nonce.is_empty());
    if completion_r1.permits_channel_effects()
        && (not_submitted_status
            || (status_panel_terminal_committed && status_panel_completion_committed))
        && !preserve_inflight_for_cleanup_retry
    {
        crate::services::discord::adk_session::post_adk_turn_terminal_status(
            crate::services::discord::adk_session::TurnTerminalStatus {
                session_key: adk_session_key.as_deref(),
                name: adk_session_name.as_deref(),
                model: Some(provider.as_str()),
                status: if not_submitted_status {
                    AWAITING_USER
                } else {
                    final_session_status
                },
                provider: &provider,
                session_info: adk_session_info.as_deref(),
                tokens: persisted_context_tokens(
                    accumulated_input_tokens,
                    accumulated_cache_create_tokens,
                    accumulated_cache_read_tokens,
                    accumulated_output_tokens,
                ),
                cwd: adk_cwd.as_deref(),
                dispatch_id: dispatch_id.as_deref(),
                thread_channel_id: adk_session_name.as_deref().and_then(
                    crate::services::discord::adk_session::parse_thread_channel_id_from_name,
                ),
                channel_id: Some(channel_id),
                agent_id: role_binding
                    .as_ref()
                    .map(|binding| binding.role_id.as_str()),
                turn_nonce: inflight_state.turn_nonce.as_deref(),
            },
        )
        .await;
    } else if status_panel_terminal_committed && !status_panel_completion_committed {
        tracing::warn!(
            provider = %provider.as_str(),
            channel_id = channel_id.get(),
            "turn bridge withheld final idle status because status-panel completion edit did not commit"
        );
    }
    let run_key = adk_session_key.as_deref();
    let close = channel_writeback::close_isolated_run_session;
    close(
        &shared_owned,
        &provider,
        channel_id,
        run_key,
        &inflight_state,
    )
    .await;

    if completion_r1.permits_channel_effects()
        && !bridge_relay_delegated_to_watcher
        && should_resume_watcher_after_turn(
            defer_watcher_resume,
            has_queued_turns,
            can_chain_locally,
        )
        && let Some(offset) = tmux_last_offset
    {
        finalize_epilogue::resume_pinned_watcher(
            &shared_owned.tmux_watchers,
            watcher_delivery_pin.as_ref(),
            offset,
        );
    }

    let should_record_final_turn = should_record_final_turn_transcript(
        is_prompt_too_long,
        resume_failure_detected,
        recovery_retry,
        rx_disconnected,
        tmux_handed_off,
        bridge_output_owner.is_some(),
        terminal_delivery_committed,
        preserve_inflight_for_cleanup_retry,
        &full_response,
    );

    // Update in-memory session under lock.
    let mut should_persist_transcript = false;
    let mut should_analyze_recall_feedback = false;
    let mut should_spawn_memory_capture = false;
    let mut reflect_request = None;
    let mut clear_provider_session = false;
    let capture_memory_settings = settings::memory_settings_for_binding(role_binding.as_ref());
    let (isolated_from_channel, routine_attempt_owns_turn) =
        channel_writeback::resolve_completion_scope(
            &shared_owned,
            channel_id,
            &provider,
            adk_session_key.as_deref(),
            turn_id.as_str(),
            &inflight_state,
        )
        .await;
    let routine_attempt_owns_turn = routine_attempt_owns_turn && !cancelled;
    let completion_r2 = ownership.read("completion_r2").await;
    let channel_effects_suppressed = isolated_from_channel
        || !completion_r2.permits_channel_effects()
        || channel_writeback::replay_withheld(&shared_owned, &cancel_token, &inflight_state).await;
    // #5168: path-B reflect gate. Scanned once here and reused by the
    // tool_feedback analysis below, so the transcript is walked a single time.
    let memento_tool_call_observed =
        transcript_contains_explicit_memento_tool_call(&transcript_events);
    let isolated_run_transcript = channel_writeback::isolated_run_transcript(
        &inflight_state,
        routine_attempt_owns_turn,
        should_record_final_turn,
    );
    let session_id_to_persist = {
        let mut data = shared_owned.core.lock().await;
        if let Some(persist_transcript) = isolated_run_transcript {
            should_persist_transcript = persist_transcript;
            None
        } else if let Some(session) = data.sessions.get_mut(&channel_id) {
            if let Some(memory_plan) = plan_turn_end_memory(
                session,
                capture_memory_settings.backend,
                is_prompt_too_long,
                resume_clears_session,
                terminal_session_reset_required,
                should_record_final_turn,
            ) {
                clear_provider_session = memory_plan.clear_provider_session;
                // #4658 F1: the writeback helper leaves the channel session
                // completely unchanged for a scheduled-snapshot turn.
                let writeback = channel_writeback::apply_channel_turn_writeback(
                    session,
                    channel_effects_suppressed,
                    routine_attempt_owns_turn,
                    &memory_plan,
                    &user_text_owned,
                    &full_response,
                    new_session_id.as_deref(),
                );
                should_persist_transcript = writeback.persist_transcript;
                // A snapshot turn must not reflect/capture the channel session
                // either — both mutate or summarize `data.sessions[channel_id]`.
                if !channel_effects_suppressed {
                    // #5168: the model owns memento recall now (path B), so the
                    // session's reflect gate is armed by the model's OWN memento
                    // tool calls in this turn's transcript. Runs after the
                    // writeback so the flag lands on the session id this turn
                    // just established, and before the reflect take below so a
                    // session that ends on the same turn still reflects.
                    note_memento_context_from_turn(
                        session,
                        channel_effects_suppressed,
                        memento_tool_call_observed,
                    );
                    if let Some(reason) = memory_plan.session_end_reason {
                        reflect_request = take_memento_reflect_request(
                            session,
                            &capture_memory_settings,
                            &provider,
                            role_binding.as_ref(),
                            channel_id.get(),
                            reason,
                        );
                    }
                    should_spawn_memory_capture = memory_plan.spawn_capture;
                }
                should_analyze_recall_feedback = memory_plan.analyze_recall_feedback;
                writeback.session_id_to_persist
            } else {
                None
            }
        } else {
            None
        }
    };

    channel_writeback::persist_provider_session(
        channel_effects_suppressed,
        clear_provider_session,
        adk_session_key.as_deref(),
        (
            session_id_to_persist.as_deref(),
            new_raw_provider_session_id.as_deref(),
        ),
        &provider,
        channel_id,
        shared_owned.api_port,
    )
    .await;

    let memory_role_id = resolve_memory_role_id(
        role_binding
            .as_ref()
            .map(|binding| binding.role_id.as_str()),
    );
    let mut recall_feedback_analysis =
        if should_analyze_recall_feedback || memento_tool_call_observed {
            Some(analyze_recall_feedback_turn(&transcript_events))
        } else {
            None
        };
    let reminders_allowed = !channel_effects_suppressed
        && prelude_completed
        && prelude_lifecycle::settle(
            shared_owned.pg_pool.as_ref(),
            &provider,
            &inflight_state,
            &turn_id,
        )
        .await;
    if reminders_allowed
        && let Some(analysis) = recall_feedback_analysis.as_ref()
        && let Some(reminder) = channel_writeback::feedback_reminder_to_stash(
            channel_effects_suppressed,
            build_voluntary_feedback_reminder(analysis),
        )
    {
        // #4658 F1: gated on channel ownership above — a scheduled-snapshot turn
        // never reaches this stash (see feedback_reminder_to_stash).
        // #4307 PR-B: stash the reminder (provider-scoped key) so the NEXT turn's
        // intake takes it and injects it into the model context (turn N+1). The
        // transcript event below only records it in the session_transcripts DB —
        // the stash is the channel that reaches the next prompt. Borrow before
        // the move into `reminder_transcript_event`. A stash failure only loses
        // the next-turn nudge (the transcript record still lands), so warn+skip.
        if let Err(error) = super::recovery_text::store_voluntary_feedback_reminder(
            shared_owned.pg_pool.as_ref(),
            &provider,
            channel_id.get(),
            &reminder,
        ) {
            tracing::warn!(
                channel_id = channel_id.get(),
                turn_id = turn_id.as_str(),
                provider = provider.as_str(),
                error = %error,
                "failed to stash voluntary tool_feedback reminder for next-turn injection"
            );
        }
        SessionTranscriptEvent::append(&mut transcript_events, reminder_transcript_event(reminder));
        recall_feedback_analysis = Some(analyze_recall_feedback_turn(&transcript_events));
    }
    // #4196: stash an uncommitted-worktree warning for the next intake using
    // the existing #3792 detector. Only the channel owner may affect the session.
    // A clean worktree returns None; a failed stash leaves the channel-post backstop.
    if reminders_allowed
        && let Some(wip_warning) =
            super::super::turn_end_wip_warning::turn_end_wip_warning_text(Some(&inflight_state))
        && let Err(error) = super::recovery_text::store_turn_end_wip_warning(
            shared_owned.pg_pool.as_ref(),
            &provider,
            channel_id.get(),
            &wip_warning,
        )
    {
        tracing::warn!(
            channel_id = channel_id.get(),
            turn_id = turn_id.as_str(),
            provider = provider.as_str(),
            error = %error,
            "failed to stash turn-end WIP warning for next-turn injection"
        );
    }
    let model_token_usage = TurnTokenUsage {
        input_tokens: accumulated_input_tokens,
        cache_create_tokens: accumulated_cache_create_tokens,
        cache_read_tokens: accumulated_cache_read_tokens,
        output_tokens: accumulated_output_tokens,
    };
    let primary_turn_outcome = if cancelled {
        "cancelled"
    } else if input_not_submitted {
        "input_not_submitted"
    } else if recovery_retry {
        "recovery_retry"
    } else if is_prompt_too_long {
        "prompt_too_long"
    } else if transport_error {
        "transport_error"
    } else if bridge_output_owner == Some(BridgeOutputOwner::WatcherRelay) {
        "watcher_relay"
    } else if bridge_output_owner == Some(BridgeOutputOwner::StandbyRelay) {
        "standby_relay"
    } else if rx_disconnected && tmux_handed_off && full_response.is_empty() {
        "tmux_handoff"
    } else if full_response.trim().is_empty() {
        "empty_response"
    } else {
        "completed"
    };
    let turn_outcome = turn_analytics::pending_delivery_outcome(
        primary_turn_outcome,
        completion_guard.completion_signal(),
        preserve_inflight_for_cleanup_retry,
        bridge_skip_holder_owns_inflight,
        state.body_held_for_child_writer,
    );
    crate::services::observability::emit_turn_finished_with_dispatch_kind(
        provider.as_str(),
        channel_id.get(),
        dispatch_id.as_deref(),
        adk_session_key.as_deref(),
        Some(turn_id.as_str()),
        turn_outcome,
        turn_duration_ms(turn_start),
        rx_disconnected && tmux_handed_off && full_response.is_empty(),
        dispatch_kind.as_deref(),
    );
    let turn_quality_event_type = if matches!(
        turn_outcome,
        "completed" | "tmux_handoff" | "watcher_relay" | "standby_relay"
    ) {
        "turn_complete"
    } else {
        "turn_error"
    };
    emit_turn_quality_event(
        &provider,
        channel_id,
        dispatch_id.as_deref(),
        adk_session_key.as_deref(),
        turn_id.as_str(),
        role_binding.as_ref(),
        turn_quality_event_type,
        serde_json::json!({
            "outcome": turn_outcome,
            "terminal_delivery_committed": terminal_delivery_committed,
            "preserved_for_retry": preserve_inflight_for_cleanup_retry,
            "duration_ms": turn_duration_ms(turn_start),
            "cancelled": cancelled,
            "recovery_retry": recovery_retry,
            "transport_error": transport_error,
            "tmux_handoff": rx_disconnected && tmux_handed_off && full_response.is_empty(),
            "watcher_relay": bridge_relay_delegated_to_watcher,
            "standby_relay": bridge_output_owner == Some(BridgeOutputOwner::StandbyRelay),
        }),
    );
    let scheduled = channel_writeback::ScheduledCompletion {
        answer_committed: should_record_final_turn && !cancelled,
        empty_response: turn_outcome == "empty_response",
        full_response: &full_response,
        transcript_events: &transcript_events,
        provider_failure,
    };
    channel_writeback::record_scheduled_completion(
        &shared_owned,
        &cancel_token,
        &inflight_state,
        scheduled,
    )
    .await;

    if should_persist_transcript
        && shared_owned.pg_pool.is_some()
        && (!routine_attempt_owns_turn
            || !should_suppress_headless_delivery_for_cancel(Some(&cancel_token)))
    {
        let channel_id_text = channel_id.get().to_string();
        if let Err(e) = crate::db::session_transcripts::persist_turn_db_in_context(
            shared_owned.pg_pool.as_ref(),
            crate::db::session_transcripts::PersistSessionTranscript {
                turn_id: turn_id.as_str(),
                session_key: adk_session_key.as_deref(),
                channel_id: Some(channel_id_text.as_str()),
                agent_id: role_binding
                    .as_ref()
                    .map(|binding| binding.role_id.as_str()),
                provider: Some(provider.as_str()),
                dispatch_id: dispatch_id.as_deref(),
                user_message: &user_text_owned,
                assistant_message: &full_response,
                events: &transcript_events,
                duration_ms: Some(turn_duration_ms(turn_start)),
                turn_started_at_millis:
                    crate::db::session_transcripts::discord_message_started_at_millis(user_msg_id),
            },
            routine_attempt_owns_turn.then_some(ctx.clear_fence),
            // A silent isolated routine run keeps its evidence out of the channel's conversation.
            !inflight_state.routine_presentation.out_of_conversation(),
        )
        .await
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!("  [{ts}] ⚠ failed to persist session transcript: {e}");
        }
    }

    // #4307 PR-A: persist per-turn memento recall/feedback stats so the
    // /api/stats reader (load_memento_feedback_counts) surfaces real
    // compliance/coverage counts. Restores the writer a1492c05 dropped when it
    // removed the SQLite twin without porting the PG path. auto_tool_feedback_count
    // is always 0 now that the dead auto-submit fallback is gone.
    if shared_owned.pg_pool.is_some()
        && let Some(analysis) = recall_feedback_analysis.as_ref()
        && analysis.recall_count > 0
    {
        let stat = crate::db::session_transcripts::MementoFeedbackTurnStat {
            turn_id: turn_id.clone(),
            stat_date: chrono::Local::now().format("%Y-%m-%d").to_string(),
            agent_id: memory_role_id.clone(),
            provider: provider.as_str().to_string(),
            recall_count: i64::try_from(analysis.recall_count).unwrap_or(i64::MAX),
            manual_tool_feedback_count: i64::try_from(analysis.manual_feedback_count)
                .unwrap_or(i64::MAX),
            manual_covered_recall_count: i64::try_from(analysis.manual_covered_recall_count)
                .unwrap_or(i64::MAX),
            auto_tool_feedback_count: 0,
            covered_recall_count: i64::try_from(analysis.manual_covered_recall_count)
                .unwrap_or(i64::MAX),
        };
        if let Err(error) = crate::db::session_transcripts::record_memento_feedback_turn_stats(
            shared_owned.pg_pool.as_ref(),
            &stat,
        )
        .await
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!("  [{ts}] ⚠ failed to persist memento feedback stats: {error}");
        }
    }

    // #4658 F1: `record_api_friction_reports` calls `backend.remember(..)`,
    // landing in the agent's memento memory a live turn's recall can surface, so
    // a scheduled-snapshot turn must skip it (isolation invariant, effect #5).
    if !channel_effects_suppressed
        && shared_owned.pg_pool.is_some()
        && !api_friction_reports.is_empty()
    {
        match crate::services::api_friction::record_api_friction_reports(
            shared_owned.pg_pool.as_ref(),
            &capture_memory_settings,
            crate::services::api_friction::ApiFrictionRecordContext {
                channel_id: channel_id.get(),
                session_key: adk_session_key.as_deref(),
                dispatch_id: dispatch_id.as_deref(),
                provider: provider.as_str(),
            },
            &api_friction_reports,
        )
        .await
        {
            Ok(summary) => {
                accumulated_memory_input_tokens = accumulated_memory_input_tokens
                    .saturating_add(summary.token_usage.input_tokens);
                accumulated_memory_output_tokens = accumulated_memory_output_tokens
                    .saturating_add(summary.token_usage.output_tokens);
                for error in summary.memory_errors {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!("  [{ts}] ⚠ failed to store API friction memory: {error}");
                }
            }
            Err(error) => {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!("  [{ts}] ⚠ failed to record API friction: {error}");
            }
        }
    }

    // No user message (user_msg_id == 0) → no analytics row to key
    // (`discord:<channel>:0` is the bogus form); skip the persist.
    // An input that never reached the provider ran no turn, so it leaves no analytics row.
    if shared_owned.pg_pool.is_some()
        && !input_not_submitted
        && let Some(user_msg_id) = user_msg_id
    {
        persist_turn_analytics_row_with_handles(
            shared_owned.pg_pool.as_ref(),
            &provider,
            channel_id,
            user_msg_id,
            role_binding.as_ref(),
            dispatch_id.as_deref(),
            adk_session_key.as_deref(),
            new_session_id
                .as_deref()
                .or(session_id_to_persist.as_deref()),
            &inflight_state,
            model_token_usage,
            turn_duration_ms(turn_start),
        );
    }

    let mut background_memory_tasks = Vec::new();
    if let Some(reflect_request) = reflect_request {
        background_memory_tasks.push(BackgroundMemoryTask {
            kind: BackgroundMemoryTaskKind::Reflect,
            handle: spawn_memory_reflect_task(
                channel_id,
                capture_memory_settings.clone(),
                reflect_request,
            ),
        });
    }
    if should_spawn_memory_capture {
        let capture_request = CaptureRequest {
            provider: provider.clone(),
            role_id: memory_role_id,
            channel_id: channel_id.get(),
            session_id: resolve_memory_session_id(
                session_id_to_persist.as_deref(),
                channel_id.get(),
            ),
            dispatch_id: dispatch_id.clone(),
            user_text: user_text_owned.clone(),
            assistant_text: full_response.clone(),
        };
        background_memory_tasks.push(BackgroundMemoryTask {
            kind: BackgroundMemoryTaskKind::Capture,
            handle: spawn_memory_capture_task(channel_id, capture_memory_settings, capture_request),
        });
    }

    if !background_memory_tasks.is_empty() {
        observe_background_memory_tasks(
            channel_id,
            background_memory_tasks,
            &mut accumulated_memory_input_tokens,
            &mut accumulated_memory_output_tokens,
        )
        .await;
    }

    let completion_r3 = ownership.read("completion_r3").await;
    {
        // Registry timing starts at channel admission; fallback timing starts at bridge entry.
        let duration = if completion_r3.permits_channel_effects() {
            shared_owned
                .turn_start_times
                .remove(&channel_id)
                .map(|(_, start)| start.elapsed().as_secs_f64())
                .unwrap_or(0.0)
        } else {
            turn_start.elapsed().as_secs_f64()
        };
        let memory_usage = TokenUsage {
            input_tokens: accumulated_memory_input_tokens,
            output_tokens: accumulated_memory_output_tokens,
        };
        let (memory_input_tokens, memory_output_tokens) =
            optional_metric_token_fields(memory_usage);
        let provider_name = {
            let settings = shared_owned.settings.read().await;
            settings.provider.as_str().to_string()
        };
        let total_input_tokens = total_model_input_tokens(
            accumulated_input_tokens,
            accumulated_cache_create_tokens,
            accumulated_cache_read_tokens,
        );
        super::super::metrics::record_turn(&super::super::metrics::TurnMetric {
            channel_id: channel_id.get(),
            provider: provider_name,
            timestamp: chrono::Local::now().to_rfc3339(),
            duration_secs: duration,
            model: None, // model info from StatusUpdate not yet accumulated in turn_bridge
            input_tokens: if total_input_tokens > 0 {
                Some(total_input_tokens)
            } else {
                None
            },
            output_tokens: if accumulated_output_tokens > 0 {
                Some(accumulated_output_tokens)
            } else {
                None
            },
            memory_input_tokens,
            memory_output_tokens,
        });
    }

    if completion_r3.permits_channel_effects()
        && let Some(attempt) = restart_followup_pending.as_ref()
    {
        (shared_owned.runtime_ports.clear_restart_report)(&provider, channel_id.get(), attempt);
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ✓ Cleared restart report for channel {} (turn completed normally)",
            channel_id
        );
    }

    let synthetic_cleanup_owned = ownership
        .owns_synthetic_cleanup(terminal_delivery_settled)
        .await;
    if !synthetic_cleanup_owned {
        // Durable identity may be unchanged by RecoveryKickoff. Never use the
        // nonce-only row guard after the captured mailbox allocation changed.
        inflight_guard.defuse();
        completion_guard.relinquish_bridge_authority();
    } else if cancelled && cancel_token.restart_mode().is_some() {
        use crate::services::discord::inflight::{
            patch_restart_full_response_if_identity_unchanged,
            save_inflight_state_if_identity_unchanged,
        };

        let guarded_outcome = save_inflight_state_if_identity_unchanged(
            &inflight_state,
            "turn_bridge::restart_mode_preserve@6330",
        );
        if guarded_outcome.is_identity_mismatch_legacy() {
            let _ = patch_restart_full_response_if_identity_unchanged(
                &inflight_state,
                "turn_bridge::restart_full_response_patch@6330",
            );
        }
        inflight_guard.defuse();
    } else if preserve_inflight_for_cleanup_retry || bridge_output_owner.is_some() {
        // #3041 P1-2 (codex P1-2 R3): on a delivery-lease `Skip` the live
        // HOLDER (the watcher) owns this turn's inflight lifecycle and CLEARS
        // the row on its own success. A blind `save_inflight_state` here would
        // RACE the holder's clear: if the clear wins first and our save runs
        // second, we resurrect a STALE inflight row for an already-delivered
        // turn (recovery then sees it delivered and returns WITHOUT clearing
        // → permanent stale leak). So on the skip-holder path we use an
        // IDENTITY-GUARDED save that only rewrites when the on-disk row STILL
        // matches this turn — a holder-cleared row (Missing) or a newer turn
        // (IdentityMismatch) no-ops. When the holder FAILED (did not clear),
        // the row is still present + matching, so the refresh lands and retry
        // survives. The delegated-owner path uses the same guard so a watcher
        // clear cannot race with a bridge re-save and resurrect a delivered row.
        let identity_guarded_skip_save =
            bridge_epilogue_skip_save_is_identity_guarded(bridge_skip_holder_owns_inflight);
        let expected_identity =
            crate::services::discord::inflight::InflightTurnIdentity::from_state(&inflight_state);
        let expected_turn_start_offset = inflight_state.turn_start_offset;
        let guarded_outcome =
            crate::services::discord::inflight::save_inflight_state_if_matches_identity(
                &mut inflight_state,
                &expected_identity,
                expected_turn_start_offset,
            );
        if identity_guarded_skip_save {
            crate::services::observability::emit_inflight_lifecycle_event(
                provider.as_str(),
                channel_id.get(),
                dispatch_id.as_deref(),
                adk_session_key.as_deref(),
                Some(turn_id.as_str()),
                "skip_identity_guarded_save",
                serde_json::json!({
                    "guarded_save_outcome": format!("{guarded_outcome:?}"),
                    "user_msg_id": inflight_state.user_msg_id,
                    "turn_start_offset": inflight_state.turn_start_offset,
                }),
            );
        }
        inflight_guard.defuse();
        if let Some(owner) = bridge_output_owner {
            let lifecycle_event = match owner {
                BridgeOutputOwner::WatcherRelay => "delegated_to_watcher",
                BridgeOutputOwner::StandbyRelay => "delegated_to_standby_relay",
            };
            crate::services::observability::emit_inflight_lifecycle_event(
                provider.as_str(),
                channel_id.get(),
                dispatch_id.as_deref(),
                adk_session_key.as_deref(),
                Some(turn_id.as_str()),
                lifecycle_event,
                serde_json::json!({
                    "preserve_inflight_for_cleanup_retry": preserve_inflight_for_cleanup_retry,
                    "full_response_len": inflight_state.full_response.len(),
                    "response_sent_offset": inflight_state.response_sent_offset,
                    "watcher_owns_live_relay": inflight_state.watcher_owns_live_relay,
                    "standby_relay_owns_output": owner == BridgeOutputOwner::StandbyRelay,
                    // #1671 — record the dispatch outcome and notification
                    // kind on every bridge-side lifecycle event so
                    // same-class incidents (orphan inflight after the
                    // bridge handed off) can be triaged from log payloads
                    // alone instead of requiring a watcher-state hit.
                    "dispatch_ok": false,
                    "task_notification_kind": inflight_state
                        .task_notification_kind
                        .map(|kind| kind.as_str()),
                }),
            );
        }
    } else {
        // #3041 P1-2 (codex P1-c): the clear branch is reached IFF the pure
        // epilogue seam agrees inflight must be cleared — i.e. NOT preserving
        // for retry (a B2 Skip sets `preserve_inflight_for_cleanup_retry`) and
        // NOT delegating output. This keeps the production fork and the
        // unit-tested `bridge_epilogue_clears_inflight` seam in lockstep so a
        // Skip can never silently reach this destroy-inflight path.
        debug_assert!(
            bridge_epilogue_clears_inflight(
                preserve_inflight_for_cleanup_retry,
                bridge_output_owner.is_some(),
                cancelled && cancel_token.restart_mode().is_some(),
            ),
            "inflight clear must only run when neither preserving for retry nor delegating output"
        );
        // Only this clearing branch ends the execution; the receipt commits before the row goes.
        // A failed commit keeps the row marked instead, for boot or the next admission.
        let receipt_kept = match turn_analytics::terminal_receipt_outcome(primary_turn_outcome)
            .filter(|_| !input_runs_again)
        {
            Some(outcome) => {
                !turn_analytics::record_terminal_receipt(
                    shared_owned.pg_pool.as_ref(),
                    (&provider, channel_id, user_msg_id),
                    role_binding.as_ref(),
                    adk_session_key.as_deref(),
                    &inflight_state,
                    outcome,
                )
                .await
            }
            None => false,
        };
        // #2838 (relay-stability P0-1): detect the missing-answer vector
        // (root causes #1b / #4). We are about to clear inflight (not
        // preserving, no delegated owner). If a non-empty full_response was
        // never committed to Discord on a NORMAL turn — excluding the
        // intentional non-body paths settled via status_panel_terminal_committed
        // (cancelled, prompt-too-long, retired legacy TUI long body) — the answer is
        // destroyed with no retry. Each increment is a leaked answer.
        if !cancelled
            && !is_prompt_too_long
            && !terminal_delivery_committed
            && !status_panel_terminal_committed
            && !inflight_state.full_response.trim().is_empty()
        {
            crate::services::observability::metrics::record_relay_uncommitted_inflight_cleared(
                channel_id.get(),
                provider.as_str(),
            );
            crate::services::observability::emit_relay_delivery(
                provider.as_str(),
                channel_id.get(),
                dispatch_id.as_deref(),
                adk_session_key.as_deref(),
                Some(turn_id.as_str()),
                optional_durable_current_msg_id_from_detached(current_msg_id),
                "turn_bridge",
                "skip",
                None,
                None,
                false,
                Some("inflight cleared with undelivered full_response"),
            );
        }
        // The receipt settles this captured episode only. User IDs (including
        // zero) can be reused by a successor, so preserve the full identity and
        // nonce through the atomic clear. Legacy rows without a source boundary
        // retain the existing zero-owned compatibility path below.
        let this_turn_user_msg_id = user_msg_id.map(|id| id.get()).unwrap_or(0);
        if receipt_kept {
            tracing::warn!(
                provider = %provider.as_str(),
                channel_id = channel_id.get(),
                this_turn_user_msg_id,
                "turn bridge epilogue kept the inflight row marked: its receipt is not committed"
            );
        } else if bridge_epilogue_identity_guards_inflight_clear(this_turn_user_msg_id)
            || inflight_state.turn_start_offset.is_some()
        {
            use super::super::inflight::GuardedClearOutcome;
            match super::super::inflight::clear_inflight_state_for_captured_episode(
                &provider,
                channel_id.get(),
                &super::super::inflight::InflightTurnIdentity::from_state(&inflight_state),
                inflight_state.turn_nonce.as_deref(),
            ) {
                GuardedClearOutcome::Cleared | GuardedClearOutcome::Missing => {}
                // A newer turn's row, a restart/rebind marker or an I/O error kept the row.
                outcome => tracing::warn!(
                    provider = %provider.as_str(),
                    channel_id = channel_id.get(),
                    this_turn_user_msg_id,
                    row_finalizer_turn_id = inflight_state.effective_finalizer_turn_id(),
                    expected_save_generation = inflight_state.save_generation,
                    gate = "cas",
                    reason = ?outcome,
                    "turn bridge epilogue kept the inflight row: guarded clear did not remove it"
                ),
            }
        } else {
            // #3161 (codex P1): a zero-id turn (recovery / external-input /
            // cluster-relay synthesized) cannot be identity-guarded against a
            // non-zero id, but it MUST NOT blind-clear a row a NEWER real
            // (non-zero) owner has since written — that wipes the newer
            // owner's inflight and leaves its status panel permanently
            // non-complete (the same bug for zero-id callers). The
            // zero-owned guarded clear removes the row ONLY when the on-disk
            // `user_msg_id` is itself 0 (this zero-id turn's own row), and
            // returns `UserMsgMismatch` when a newer non-zero owner is on
            // disk — so recovery cleanup still works while a newer owner is
            // preserved.
            use super::super::inflight::GuardedClearOutcome;
            match super::super::inflight::clear_inflight_state_if_matches_zero_owned(
                &provider,
                channel_id.get(),
            ) {
                GuardedClearOutcome::Cleared | GuardedClearOutcome::Missing => {}
                GuardedClearOutcome::UserMsgMismatch => {
                    tracing::debug!(
                        "[turn_bridge] preserving inflight row in channel {}: a newer non-zero turn now owns it (this turn is zero-id)",
                        channel_id
                    );
                }
                GuardedClearOutcome::PlannedRestartSkipped
                | GuardedClearOutcome::RebindOriginSkipped => {}
                GuardedClearOutcome::IoError => {
                    tracing::warn!(
                        provider = %provider.as_str(),
                        channel_id = channel_id.get(),
                        "turn bridge epilogue zero-owned inflight guarded-clear hit IoError; sweeper will retry"
                    );
                }
            }
        }
        // Defuse the guard — cleanup already done above.
        inflight_guard.defuse();
        crate::services::observability::emit_inflight_lifecycle_event(
            provider.as_str(),
            channel_id.get(),
            dispatch_id.as_deref(),
            adk_session_key.as_deref(),
            Some(turn_id.as_str()),
            "cleared_by_bridge",
            serde_json::json!({
                "full_response_len": inflight_state.full_response.len(),
                "response_sent_offset": inflight_state.response_sent_offset,
                // #1671 — `dispatch_ok=true` here marks "bridge handled
                // the full lifecycle without delegation"; pair with the
                // notification kind so a stale `task_notification_kind`
                // pattern is searchable directly off the lifecycle event.
                "dispatch_ok": true,
                "task_notification_kind": inflight_state
                    .task_notification_kind
                    .map(|kind| kind.as_str()),
            }),
        );
    }
    let completion_r4 = ownership.read("completion_r4").await;
    if is_external_input_tui_direct && !completion_r4.permits_channel_effects() {
        completion_guard.relinquish_bridge_authority();
    }
    if completion_r4.permits_channel_effects() {
        super::super::mailbox_clear_recovery_marker(&shared_owned, channel_id).await;
    }

    // Dispatch thread sessions now stay alive after finalization so the next
    // implementation/review/rework turn can warm-resume from the same tmux.
    // New dispatch arrivals validate the managed tmux session before reuse.

    // #3038: finalization epilogue (counter decrement + queued-turn drain)
    // extracted verbatim to `finalize_epilogue.rs`. This is the LAST block of
    // the async body, so every capture is threaded by value with its original
    // ownership; behavior-preserving (see the module doc for the seam-fix note).
    finalize_epilogue::finalize_and_drain_queued_turns(
        shared_owned,
        has_queued_turns,
        preserve_inflight_for_cleanup_retry,
        gateway,
        channel_id,
        provider,
        request_owner_name,
        tmux_last_offset,
        watcher_delivery_pin,
        completion_r4.permits_channel_effects(),
    )
    .await;

    // completion_tx is sent automatically by CompletionGuard on drop
}
