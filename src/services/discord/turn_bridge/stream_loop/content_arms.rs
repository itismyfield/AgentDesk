//! Content/status/terminal stream-loop arms for `turn_bridge::spawn_turn_bridge`.

mod provider_error_presentation;
mod tui_error_classification;
mod types;

use super::super::streaming_edit_text::TuiErrorClassification;
use super::super::thinking::{redacted_thinking_transcript_event, thinking_status_line};
use super::*;
use provider_error_presentation::ProviderErrorPresentation;
use std::sync::Arc;
use tui_error_classification::resolve_tui_error;
pub(super) use types::{
    StreamContentArmContext, StreamContentArmMessage, StreamContentArmOutcome,
    StreamContentArmState,
};

fn admitted_rollout_reset(
    row: &crate::services::discord::inflight::InflightTurnState,
    generation: i64,
) -> Option<chrono::DateTime<chrono::Utc>> {
    use crate::services::discord::provider_quota_source::verified_codex_execution_reset;
    use crate::services::tui_prompt_dedupe::binding_context::{
        SpawnNonceMarker, observe_spawn_nonce_marker,
    };

    let logical = row.tmux_session_name.as_deref()?;
    let SpawnNonceMarker::Known(nonce) = observe_spawn_nonce_marker(logical) else {
        return None;
    };
    if generation != tmux_generation_file_mtime_ns(logical) {
        return None;
    }
    let started = crate::services::discord::inflight::parse_started_at_unix(&row.started_at)?;
    verified_codex_execution_reset(
        row.channel_id,
        std::path::Path::new(row.output_path.as_deref()?),
        (logical, &nonce),
        chrono::DateTime::from_timestamp(started, 0)?,
        chrono::Utc::now(),
    )
}

fn active_usage_snapshot_is_eligible_for_compact(
    provider: &ProviderKind,
    turn_source: crate::services::discord::inflight::TurnSource,
    tmux_session_name: Option<&str>,
) -> bool {
    // #4667: #4652 gated this active-usage compact arm on `Managed`, killing
    // auto-compact for interactive `ExternalInput`/`ExternalAdopted` sessions.
    // Share `compact_eligible_turn_source` with `ManagedCompactTurnIdentity::
    // capture` so the arm gate and identity capture stay in lockstep.
    *provider == ProviderKind::Claude
        && crate::services::discord::compact_eligible_turn_source(turn_source)
        && tmux_session_name.is_some_and(|name| !name.trim().is_empty())
}

#[rustfmt::skip]
pub(super) async fn handle_stream_content_message(
    message: StreamContentArmMessage,
    ctx: StreamContentArmContext<'_>,
    state: StreamContentArmState<'_>,
) -> StreamContentArmOutcome {
    if matches!(message, StreamContentArmMessage::Text { .. } | StreamContentArmMessage::Done { .. })
        && super::super::native_input::enabled() && super::super::native_input::reject_legacy_body(ctx.shared_owned, ctx.provider, state.inflight_state, ctx.cancel_token, state.full_response).await {
        // The rejected body takes the offset that measured it, so no later save pairs "" with N.
        *state.response_sent_offset = 0;
        state.inflight_state.response_sent_offset = 0;
        return StreamContentArmOutcome::ContinueDraining;
    }
    let shared_owned = Arc::clone(ctx.shared_owned);
    let gateway = Arc::clone(ctx.gateway);
    let channel_id = ctx.channel_id;
    let provider = ctx.provider.clone();
    let expected_identity = ctx.expected_identity;
    let watcher_owns_assistant_relay = ctx.watcher_owns_assistant_relay;
    let watcher_relay_available_for_turn = ctx.watcher_relay_available_for_turn;
    let standby_relay_owns_output = ctx.standby_relay_owns_output;
    let terminal_control_ready_observed = ctx.terminal_control_ready_observed;
    let streaming_rollover_frozen_msg_ids = ctx.streaming_rollover_frozen_msg_ids;
    let context_compact_lower_bound_tokens = ctx.context_compact_lower_bound_tokens;
    let context_window_tokens = ctx.context_window_tokens;
    let context_compact_percent = ctx.context_compact_percent;

    let mut state_dirty = *state.state_dirty;
    let mut full_response = std::mem::take(state.full_response);
    let mut current_tool_line = state.current_tool_line.take();
    let mut prev_tool_status = state.prev_tool_status.take();
    let mut last_tool_name = state.last_tool_name.take();
    let mut last_tool_summary = state.last_tool_summary.take();
    let any_tool_used = *state.any_tool_used;
    let mut has_post_tool_text = *state.has_post_tool_text;
    let mut response_sent_offset = *state.response_sent_offset;
    let last_edit_text = std::mem::take(state.last_edit_text);
    let mut new_session_id = state.new_session_id.take();
    let mut new_raw_provider_session_id = state.new_raw_provider_session_id.take();
    let inflight_state = &mut *state.inflight_state;
    let mut transcript_events = std::mem::take(state.transcript_events);
    let mut session_handshake_seen = *state.session_handshake_seen;
    let mut streamed_assistant_text_this_turn = *state.streamed_assistant_text_this_turn;
    let mut last_assistant_text_line = state.last_assistant_text_line.take();
    let mut status_panel_dirty = *state.status_panel_dirty;
    let mut recovery_retry = *state.recovery_retry;
    let mut pending_long_running_open_after_state_save =
        state.pending_long_running_open_after_state_save.take();
    let mut long_running_placeholder_active = state.long_running_placeholder_active.take();
    let mut pending_long_running_retarget_after_state_save =
        state.pending_long_running_retarget_after_state_save.take();
    let mut terminal_full_replay_cleanup_msg_ids =
        std::mem::take(state.terminal_full_replay_cleanup_msg_ids);
    let mut active_background_child_session_ids =
        std::mem::take(state.active_background_child_session_ids);
    let mut done = *state.done;
    let mut terminal_control_drain_until = *state.terminal_control_drain_until;
    let mut transport_error = *state.transport_error;
    let mut tui_error_classification = *state.tui_error_classification;
    let mut resume_failure_detected = *state.resume_failure_detected;
    let mut bridge_confirmed_response_sent_offset =
        *state.bridge_confirmed_response_sent_offset;
    let mut terminal_session_reset_required = *state.terminal_session_reset_required;
    let mut accumulated_input_tokens = *state.accumulated_input_tokens;
    let mut accumulated_cache_create_tokens = *state.accumulated_cache_create_tokens;
    let mut accumulated_cache_read_tokens = *state.accumulated_cache_read_tokens;
    let mut accumulated_output_tokens = *state.accumulated_output_tokens;

    macro_rules! finish {
        ($outcome:expr) => {{
            *state.state_dirty = state_dirty;
            *state.full_response = full_response;
            *state.current_tool_line = current_tool_line;
            *state.prev_tool_status = prev_tool_status;
            *state.last_tool_name = last_tool_name;
            *state.last_tool_summary = last_tool_summary;
            *state.any_tool_used = any_tool_used;
            *state.has_post_tool_text = has_post_tool_text;
            *state.response_sent_offset = response_sent_offset;
            *state.last_edit_text = last_edit_text;
            *state.new_session_id = new_session_id;
            *state.new_raw_provider_session_id = new_raw_provider_session_id;
            *state.transcript_events = transcript_events;
            *state.session_handshake_seen = session_handshake_seen;
            *state.streamed_assistant_text_this_turn = streamed_assistant_text_this_turn;
            *state.last_assistant_text_line = last_assistant_text_line;
            *state.status_panel_dirty = status_panel_dirty;
            *state.recovery_retry = recovery_retry;
            *state.pending_long_running_open_after_state_save =
                pending_long_running_open_after_state_save;
            *state.long_running_placeholder_active = long_running_placeholder_active;
            *state.pending_long_running_retarget_after_state_save =
                pending_long_running_retarget_after_state_save;
            *state.terminal_full_replay_cleanup_msg_ids = terminal_full_replay_cleanup_msg_ids;
            *state.active_background_child_session_ids = active_background_child_session_ids;
            *state.done = done;
            *state.terminal_control_drain_until = terminal_control_drain_until;
            *state.transport_error = transport_error;
            *state.tui_error_classification = tui_error_classification;
            *state.resume_failure_detected = resume_failure_detected;
            *state.bridge_confirmed_response_sent_offset =
                bridge_confirmed_response_sent_offset;
            *state.terminal_session_reset_required = terminal_session_reset_required;
            *state.accumulated_input_tokens = accumulated_input_tokens;
            *state.accumulated_cache_create_tokens = accumulated_cache_create_tokens;
            *state.accumulated_cache_read_tokens = accumulated_cache_read_tokens;
            *state.accumulated_output_tokens = accumulated_output_tokens;
            return $outcome;
        }};
    }

    match message {
        StreamContentArmMessage::Init {
                            session_id: sid,
                            raw_session_id,
                        } => {
                            crate::services::provider::session_prompt::observe(ctx.cancel_token, raw_session_id.as_deref().unwrap_or(&sid));
                            new_session_id = Some(sid.clone());
                            new_raw_provider_session_id =
                                raw_session_id.or_else(|| Some(sid.clone()));
                            inflight_state.session_id = Some(sid);
                            // #2451 H5: explicit handshake witness — the
                            // provider has answered with a bound session.
                            // Any subsequent empty-response classification
                            // can rely on this instead of elapsed-time
                            // guessing.
                            session_handshake_seen = true;
                            state_dirty = true;
                        }
        StreamContentArmMessage::Text { content } => {
                            if content.is_empty() {
                                finish!(StreamContentArmOutcome::SkipRemainderOfDrainIteration);
                            }
                            streamed_assistant_text_this_turn = true;
                            // #3608: normalize the chunk boundary so a tool-use
                            // `\n\n` separator + a chunk that itself begins with
                            // blank lines does not accumulate into `\n\n\n\n`.
                            chunk_compose::append_streamed_text_chunk(&mut full_response, &content);
                            inflight_state.routine_presentation.observe_message(&content);
                            if (watcher_owns_assistant_relay && watcher_relay_available_for_turn)
                                || standby_relay_owns_output
                            {
                                response_sent_offset = full_response.len();
                                inflight_state.response_sent_offset = response_sent_offset;
                            }
                            // #1255: remember the last non-empty single-line
                            // assistant prose so we can surface it on a
                            // long-running tool placeholder card. Mid-stream
                            // chunks routinely contain newlines, so we walk
                            // backwards through the lines and pick the most
                            // recent non-empty one.  `Text` events arrive
                            // before the immediately-following `ToolUse` event
                            // in Claude Code's stream ordering, so this
                            // captures the right hint without buffering.
                            if let Some(line) = content
                                .lines()
                                .filter(|l| !l.trim().is_empty())
                                .next_back()
                                .map(str::trim)
                                .map(str::to_string)
                            {
                                last_assistant_text_line = Some(line);
                            }
                            SessionTranscriptEvent::append(
                                &mut transcript_events,
                                SessionTranscriptEvent {
                                    content: content.clone(),
                                    status: Some("success".to_string()),
                                    ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Assistant)
                                },
                            );
                            if any_tool_used {
                                has_post_tool_text = true;
                                inflight_state.has_post_tool_text = true;
                            }
                            super::super::super::formatting::preserve_previous_tool_status(
                                &mut prev_tool_status,
                                current_tool_line.as_deref(),
                                None,
                            );
                            current_tool_line = None;
                            last_tool_name = None;
                            last_tool_summary = None;
                            inflight_state.full_response = full_response.clone();
                            state_dirty = true;
                        }
        StreamContentArmMessage::Thinking { summary } => {
                            let display = thinking_status_line();
                            status_panel_dirty |= record_status_panel_events(
                                shared_owned.as_ref(),
                                channel_id,
                                vec![StatusEvent::Heartbeat],
                            );
                            // #1113 implicit-terminate: a Thinking event after an
                            // unfinished ToolUse means the agent moved on without
                            // emitting a ToolResult. Promote the orphaned tool to
                            // its terminal (⚠) form before stashing in prev so the
                            // user does not see a stale ⚙ indicator.
                            let prev_for_preserve = current_tool_line
                                .as_deref()
                                .map(super::super::super::formatting::finalize_in_progress_tool_status);
                            super::super::super::formatting::preserve_previous_tool_status(
                                &mut prev_tool_status,
                                prev_for_preserve.as_deref(),
                                Some(display.as_str()),
                            );
                            current_tool_line = Some(display);
                            last_tool_name = None;
                            last_tool_summary = None;
                            // Thinking payloads can contain raw model reasoning.
                            // Keep them out of the user-visible Discord response
                            // and use only a neutral progress marker.
                            state_dirty = true;
                            SessionTranscriptEvent::append(
                                &mut transcript_events,
                                redacted_thinking_transcript_event(summary),
                            );
                        }
        StreamContentArmMessage::Done {
                            result,
                            session_id: sid,
                        } => {
                            if let Some(ref sid) = sid { crate::services::provider::session_prompt::observe(ctx.cancel_token, sid); }
                            let session_died_retry = result == "__session_died_retry__";
                            if !session_died_retry && !ctx.herdr_aborted {
                                inflight_state.routine_presentation.observe_terminal(&result);
                            }
                            if !session_died_retry { ctx.cancel_token.native_stop.completed(); }
                            if session_died_retry {
                                // Recovery reader requests the generic Discord-history
                                // auto-retry when the resumed session dies pre-completion.
                                recovery_retry = true;
                            }
                            if pending_long_running_open_after_state_save.take().is_some() {
                                inflight_state.long_running_placeholder_active = false;
                                let _ = crate::services::discord::inflight::
                                    clear_long_running_placeholder_if_matches_identity(
                                        &provider,
                                        channel_id.get(),
                                        expected_identity,
                                        "turn_bridge::stream_loop::done_pending_placeholder_clear",
                                    );
                            }
                            // #1255: close an Active long-run card at turn finish; idempotent after ToolResult completion.
                            if let Some((key, snapshot, close_trigger, ack_consumed)) =
                                long_running_placeholder_active.take()
                            {
                                let target = if session_died_retry || ctx.herdr_aborted {
                                    super::super::super::placeholder_controller::PlaceholderLifecycle::Aborted
                                } else {
                                    super::super::super::placeholder_controller::PlaceholderLifecycle::Completed
                                };
                                let pending_retarget_matches_key =
                                    pending_long_running_retarget_after_state_save
                                        .as_ref()
                                        .is_some_and(|(pending_key, _, _, _, _)| {
                                            *pending_key == key
                                        });
                                if pending_retarget_matches_key {
                                    let _ = pending_long_running_retarget_after_state_save.take();
                                    shared_owned.ui.placeholder_controller.detach(&key);
                                    inflight_state.long_running_placeholder_active = false;
                                } else {
                                    let outcome = shared_owned
                                        .ui
                                        .placeholder_controller
                                        .transition(gateway.as_ref(), key.clone(), target)
                                        .await;
                                    // Re-stash `EditFailed` for streaming/sweeper retry; clear the flag only after a committed/already-terminal transition.
                                    use super::super::super::placeholder_controller::PlaceholderControllerOutcome::*;
                                    if matches!(outcome, Edited | Coalesced | AlreadyTerminal) {
                                        inflight_state.long_running_placeholder_active = false;
                                    } else {
                                        long_running_placeholder_active =
                                            Some((key, snapshot, close_trigger, ack_consumed));
                                    }
                                }
                            }
                            let preserve_progress = !matches!(stream_body_ownership_peek(
                                channel_id, inflight_state, gateway.can_deliver_directly(),
                            ), Ok(false));
                            if preserve_progress {
                                // Admission may have merged newer durable progress under its lock.
                                full_response.clone_from(&inflight_state.full_response);
                                response_sent_offset = inflight_state.response_sent_offset;
                            }
                            let posted = full_response.get(..response_sent_offset).map(str::to_owned);
                            // A tool boundary trims trailing spaces from the body, so only text-only turns compare exactly.
                            let replaces_posted = !preserve_progress && !any_tool_used
                                && done_replaces_posted_parts(&provider, posted.as_deref(), response_sent_offset, &result);
                            if replaces_posted {
                                // The provider's Done supersedes posted parts even where the resolver keeps the stream.
                                full_response.clone_from(&result);
                                sync_response_delivery_state(&full_response, &mut response_sent_offset, inflight_state);
                            } else if (!preserve_progress || result.starts_with(&full_response))
                                && let Some(resolved) = resolve_done_response(
                                &full_response,
                                &result,
                                any_tool_used,
                                has_post_tool_text,
                            ) {
                                full_response = resolved;
                                // #3419 R3 (codex MEDIUM): a short sentinel/tool-only
                                // resolved body shrinks full_response below a prior
                                // streamed offset that the >8000-byte replay gate
                                // (`done_result_requires_full_terminal_replay`) does not
                                // reset → out of bounds (watcher empty-slice wedge).
                                // `sync_response_delivery_state` clamps to len AND walks
                                // back to a valid char boundary (a bare `.min(len())`
                                // could land mid multibyte char) and mirrors both.
                                sync_response_delivery_state(
                                    &full_response,
                                    &mut response_sent_offset,
                                    inflight_state,
                                );
                            }
                            if replaces_posted || !preserve_progress && !rollover_parts_stay_posted(&provider, posted.as_deref(), &result) && done_result_requires_full_terminal_replay(
                                &full_response,
                                &result,
                                response_sent_offset,
                                streamed_assistant_text_this_turn,
                            ) {
                                tracing::info!(
                                    target: "agentdesk::codex_rollout_handoff",
                                    provider = %provider.as_str(),
                                    channel_id = channel_id.get(),
                                    previous_response_sent_offset = response_sent_offset,
                                    full_response_len = full_response.len(),
                                    done_result_len = result.len(),
                                    frozen_rollover_messages = streaming_rollover_frozen_msg_ids.len(),
                                    "turn_bridge reset terminal delivery offset for authoritative Done body"
                                );
                                terminal_full_replay_cleanup_msg_ids =
                                    streaming_rollover_frozen_msg_ids.clone();
                                #[cfg(any(test, feature = "test-support"))]
                                super::super::record_stream_test_event(channel_id.get(), "replay");
                                response_sent_offset = 0;
                            }
                            #[cfg(any(test, feature = "test-support"))]
                            super::super::record_stream_test_event(channel_id.get(), format!("done-body={:?}/{}", full_response, response_sent_offset));
                            if let Some(s) = sid {
                                new_session_id = Some(s.clone());
                                inflight_state.session_id = Some(s);
                            }
                            if !session_died_retry && !ctx.herdr_aborted {
                                SessionTranscriptEvent::append(
                                    &mut transcript_events,
                                    SessionTranscriptEvent {
                                        summary: Some(if result.trim().is_empty() {
                                            "Turn completed".to_string()
                                        } else {
                                            truncate_str(&result, 120).to_string()
                                        }),
                                        content: result,
                                        status: Some(inflight_state.routine_presentation.result_status().to_string()),
                                        ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Result)
                                    },
                                );
                            }
                            if session_died_retry || ctx.herdr_aborted {
                                close_all_tracked_background_children(
                                    shared_owned.pg_pool.as_ref(),
                                    &mut active_background_child_session_ids,
                                    "aborted",
                                    "turn done",
                                )
                                .await;
                            }
                            state_dirty = true;
                            done = true;
                            // #2449: only arm the 250ms drain when handoff is still
                            // ambiguous; fresh managed turns may pre-stamp runtime_kind.
                            if !terminal_control_ready_observed {
                                terminal_control_drain_until = Some(
                                    std::time::Instant::now()
                                        + std::time::Duration::from_millis(250),
                                );
                            }
                        }
        StreamContentArmMessage::Error { message, .. } if message.starts_with("NotSent(") => {
                            // A held input never started a provider turn or a queue-completion edge.
                            transport_error = true;
                            recovery_retry = false;
                            resume_failure_detected = false;
                            full_response.clear();
                            response_sent_offset = 0;
                            inflight_state.response_sent_offset = 0;
                            current_tool_line = None;
                            tui_error_classification = TuiErrorClassification::not_submitted();
                            let key = crate::services::discord::turn_finalizer::TurnKey::new(
                                channel_id,
                                inflight_state.effective_finalizer_turn_id(),
                                shared_owned.restart.current_generation,
                            ).with_episode_nonce(inflight_state.turn_nonce.as_deref());
                            shared_owned.turn_finalizer.note_terminal_disposition_settled(key, false, shared_owned.clone());
                            tracing::info!(%channel_id, %message, "owner input held without provider recovery or completion");
                            state_dirty = true;
                            done = true;
                            terminal_control_drain_until = None;
                        }
        StreamContentArmMessage::Error { message, stderr } => {
                            let budget = provider == ProviderKind::Antigravity
                                && stale_resume::inline_media_budget_exceeded(&message, &stderr);
                            let recover_budget = budget && ctx.resumed && !done && !any_tool_used && !inflight_state.any_tool_used
                                && active_background_child_session_ids.is_empty() && full_response.is_empty()
                                && !crate::services::provider::cancel_requested(Some(ctx.cancel_token));
                            let is_stale_resume = if budget {
                                recover_budget
                            } else {
                                stream_error_has_stale_resume_error(&message, &stderr)
                            };
                            // A protected attempt is judged before provider recovery, presentation or reset; a held body stays.
                            let ordinary = crate::services::discord::replay_policy::error_is_ordinary(shared_owned.pg_pool.as_ref(), ctx.cancel_token, inflight_state, is_stale_resume).await;
                            recovery_retry = recovery_retry || (ordinary && !budget && super::provider_recovery::on_error(&shared_owned, &provider, channel_id, ctx.recovery_lease, expected_identity, inflight_state, !done, any_tool_used || !active_background_child_session_ids.is_empty(), &full_response, &message, &stderr).await);
                            let session_reset_required = ordinary && ((budget && !recover_budget) || stream_error_requires_terminal_session_reset(&message, &stderr));
                            let error_resolution = resolve_tui_error(&provider, &message, &stderr, || {
                                inflight_state.tui_terminal_error.as_ref()?;
                                if let Some(generation) = inflight_state.tui_terminal_generation_mtime_ns {
                                    return admitted_rollout_reset(inflight_state, generation);
                                }
                                let owner = ctx.cancel_token.herdr_interrupt_state()?;
                                let start = owner.turn_start.get()?;
                                let now = chrono::Utc::now();
                                crate::services::discord::provider_quota_source::verified_codex_execution_reset(
                                    channel_id.get(), &start.source,
                                    (&owner.owner.logical_key, &start.execution_nonce),
                                    start.submitted_at.unwrap_or(now), now,
                                )
                            });
                            tui_error_classification =
                                error_resolution.tui_error_classification;
                            transport_error = !recovery_retry;
                            match error_resolution.presentation {
                                _ if !ordinary => { transport_error &= !is_stale_resume; resume_failure_detected |= is_stale_resume; }
                                ProviderErrorPresentation::PromptTooLong(guidance) => {
                                    // Prompt too long is not a terminal failure — user can retry
                                    // with a shorter message or /compact. Don't mark as transport error.
                                    transport_error = false;
                                    full_response = guidance;
                                }
                                ProviderErrorPresentation::Failure(guidance) => {
                                    if is_stale_resume {
                                        // Recoverable stale resume: auto-retry with a fresh provider
                                        // session instead of failing the current dispatch/turn.
                                        transport_error = false;
                                        resume_failure_detected = true;
                                    }
                                    full_response = guidance;
                                }
                            }
                            if ordinary {
                                sync_terminal_error_delivery_state_for_bridge_owner(&full_response, &mut response_sent_offset, &mut bridge_confirmed_response_sent_offset,
                                    inflight_state, channel_id, watcher_owns_assistant_relay && watcher_relay_available_for_turn);
                            }
                            SessionTranscriptEvent::append(
                                &mut transcript_events,
                                SessionTranscriptEvent {
                                    tool_name: last_tool_name.clone(),
                                    summary: Some(message.clone()),
                                    content: if stderr.trim().is_empty() {
                                        message.clone()
                                    } else {
                                        format!("{message}\n{stderr}")
                                    },
                                    status: Some("error".to_string()),
                                    is_error: true,
                                    ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Error)
                                },
                            );
                            if session_reset_required {
                                terminal_session_reset_required = true;
                                clear_local_session_state(
                                    &mut new_session_id,
                                    &mut new_raw_provider_session_id,
                                    inflight_state,
                                );
                                let ts = chrono::Local::now().format("%H:%M:%S");
                                tracing::warn!(
                                    "  [{ts}] ⚠ Clearing stored provider session after terminal {} session failure (channel {})",
                                    provider.as_str(),
                                    channel_id,
                                );
                            }
                            close_all_tracked_background_children(
                                shared_owned.pg_pool.as_ref(),
                                &mut active_background_child_session_ids,
                                "aborted",
                                "stream error",
                            )
                            .await;
                            state_dirty = true;
                            done = true;
                            terminal_control_drain_until = None;
                        }
        StreamContentArmMessage::ActiveUsageSnapshot {
                            model,
                            input_tokens,
                            cache_create_tokens,
                            cache_read_tokens,
                        } => {
                            let managed_turn = crate::services::discord::
                                ManagedCompactTurnIdentity::capture(inflight_state);
                            if active_usage_snapshot_is_eligible_for_compact(
                                &provider,
                                inflight_state.turn_source,
                                inflight_state.tmux_session_name.as_deref(),
                            ) {
                                let _ = crate::services::claude_compact_trigger::observe_active_usage(
                                    managed_turn.expect("eligible active usage has managed turn identity"),
                                    &provider,
                                    model.as_deref(),
                                    (Some(input_tokens), Some(cache_create_tokens), Some(cache_read_tokens)),
                                    context_compact_percent,
                                    context_compact_lower_bound_tokens,
                                );
                            }
                        }
        StreamContentArmMessage::StatusUpdate {
                            input_tokens,
                            cache_create_tokens,
                            cache_read_tokens,
                            output_tokens,
                        } => {
                            let has_context_token_data = input_tokens.is_some()
                                || cache_create_tokens.is_some()
                                || cache_read_tokens.is_some();
                            // Token fields are provider-normalized snapshots,
                            // not deltas. Claude reports uncached input,
                            // cache writes, and cache reads separately, while
                            // other providers may omit unavailable cache
                            // fields. Keep the largest context-occupancy
                            // snapshot seen in this turn so late partial
                            // status events cannot make the live panel shrink.
                            if has_context_token_data {
                                apply_context_token_update(
                                    &mut accumulated_input_tokens,
                                    &mut accumulated_cache_create_tokens,
                                    &mut accumulated_cache_read_tokens,
                                    input_tokens,
                                    cache_create_tokens,
                                    cache_read_tokens,
                                );
                            }
                            if let Some(ot) = output_tokens {
                                accumulated_output_tokens = accumulated_output_tokens.max(ot);
                            }
                            if has_context_token_data {
                                let context_provider_session_id = new_raw_provider_session_id
                                    .as_deref()
                                    .or(new_session_id.as_deref())
                                    .or(inflight_state.session_id.as_deref());
                                let context_dirty = shared_owned
                                    .ui
                                    .placeholder_live_events
                                    .set_context_panel_usage(
                                        channel_id,
                                        context_provider_session_id,
                                        accumulated_input_tokens,
                                        accumulated_cache_create_tokens,
                                        accumulated_cache_read_tokens,
                                        context_window_tokens,
                                        context_compact_percent,
                                    );
                                status_panel_dirty |= context_dirty;
                            }
                        }
        StreamContentArmMessage::StatusEvents { events } => {
                            status_panel_dirty |= record_status_panel_events(
                                shared_owned.as_ref(),
                                channel_id,
                                events,
                            );
                        }
    }

    finish!(StreamContentArmOutcome::ContinueDraining);
}

#[cfg(test)]
mod tests {
    use super::active_usage_snapshot_is_eligible_for_compact;
    use crate::services::discord::inflight::TurnSource;
    use crate::services::provider::ProviderKind;

    /// #4667 mutation guard: live usage telemetry arms compacting for
    /// `Managed` AND interactive `ExternalInput`/`ExternalAdopted` Claude
    /// turns tied to a physical tmux pane. Restoring the #4652 `Managed`-only
    /// predicate makes the `ExternalInput`/`ExternalAdopted` asserts FAIL.
    /// `MonitorTriggered` (synthetic auto-turn) stays gated out.
    #[test]
    fn active_usage_compact_gate_allows_managed_and_external_interactive_turns() {
        for turn_source in [
            TurnSource::Managed,
            TurnSource::ExternalInput,
            TurnSource::ExternalAdopted,
        ] {
            assert!(
                active_usage_snapshot_is_eligible_for_compact(
                    &ProviderKind::Claude,
                    turn_source,
                    Some("tmux-4631"),
                ),
                "{turn_source:?} must arm compact trigger state"
            );
        }
        assert!(
            !active_usage_snapshot_is_eligible_for_compact(
                &ProviderKind::Claude,
                TurnSource::MonitorTriggered,
                Some("tmux-4631"),
            ),
            "MonitorTriggered must not create compact trigger state"
        );
        assert!(!active_usage_snapshot_is_eligible_for_compact(
            &ProviderKind::Claude,
            TurnSource::Managed,
            None,
        ));
        assert!(!active_usage_snapshot_is_eligible_for_compact(
            &ProviderKind::Claude,
            TurnSource::Managed,
            Some("   "),
        ));
        assert!(!active_usage_snapshot_is_eligible_for_compact(
            &ProviderKind::Codex,
            TurnSource::Managed,
            Some("tmux-4631"),
        ));
    }
}
