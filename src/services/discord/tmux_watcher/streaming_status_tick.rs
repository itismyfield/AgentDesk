use super::*;
use crate::services::discord::http::{edit_channel_message, send_channel_message};
use crate::services::tui_o::cutover::{BodyClaim, BodySend, claim_then_send_at};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

mod provider_output_guard;
use provider_output_guard::{guard_rollover, guard_streaming_frame};
#[path = "streaming_status_tick/types.rs"]
mod types;
pub(super) use types::*;
#[cfg(any(test, feature = "test-support"))]
#[path = "streaming_status_tick/committed_progress_test_support.rs"]
pub mod committed_progress_test_support;
#[cfg(test)]
#[path = "streaming_status_tick/committed_progress_tests.rs"]
pub(in crate::services::discord) mod committed_progress_tests;
#[path = "streaming_status_tick/existing_panel_update.rs"]
mod existing_panel_update;
#[path = "streaming_status_tick/legacy_state.rs"]
mod legacy_state;

pub(super) async fn update_streaming_status_tick(
    ctx: &StreamingStatusTickContext<'_>,
    turn: StreamingStatusTickTurn<'_>,
    render: &mut StreamingRenderState<'_>,
    panel: &mut StatusPanelState<'_>,
    suppress: &mut StreamingSuppressState<'_>,
) -> StreamingStatusTickOutcome {
    let first_nonce = crate::services::discord::inflight::load_inflight_state(
        ctx.watcher_provider,
        ctx.channel_id.get(),
    )
    .filter(|row| {
        ctx.turn_identity
            .is_some_and(|identity| identity.matches_state(row))
            && row.tmux_session_name.as_deref() == Some(ctx.tmux_session_name.as_str())
            && row.output_path.as_deref() == Some(ctx.output_path.as_str())
            && row.turn_nonce.as_deref() == ctx.turn_nonce
    })
    .and_then(|row| row.turn_nonce);
    crate::services::tui_o::cutover::wait_codex_first(ctx.channel_id.get(), first_nonce.as_deref())
        .await;
    let http = ctx.http;
    let shared = ctx.shared;
    let channel_id = ctx.channel_id;
    let watcher_provider = ctx.watcher_provider;
    let tmux_session_name = ctx.tmux_session_name;
    let output_path = ctx.output_path;
    let turn_delivered = ctx.turn_delivered;
    let data_start_offset = turn.data_start_offset;
    let current_offset = turn.current_offset;
    let full_response = turn.full_response;
    let tool_state = turn.tool_state;
    let task_notification_kind = turn.task_notification_kind;
    let status_panel_started_at = turn.status_panel_started_at;
    let single_message_panel_footer_mode = turn.single_message_panel_footer_mode;
    let restored_injected_prompt_message_id = turn.restored_injected_prompt_message_id;

    // Update Discord placeholder at configurable interval
    if render.last_status_update.elapsed() >= crate::services::discord::status_update_interval() {
        #[cfg(any(test, feature = "test-support"))]
        crate::services::discord::inflight::o_seed_observation::record_event(
            watcher_provider,
            channel_id.get(),
            "streaming_tick",
        );
        let last_status_update = tokio::time::Instant::now();
        let mut spin_idx = *render.spin_idx;
        let mut placeholder_msg_id = *render.placeholder_msg_id;
        let mut placeholder_from_restored_inflight = *render.placeholder_from_restored_inflight;
        let mut last_edit_text = (*render.last_edit_text).clone();
        let mut response_sent_offset = *render.response_sent_offset;
        let mut watcher_streaming_rollover_frozen_msg_ids =
            (*render.watcher_streaming_rollover_frozen_msg_ids).clone();
        let mut status_panel_msg_id = *panel.status_panel_msg_id;
        let mut last_status_panel_text = (*panel.last_status_panel_text).clone();
        let mut turn_is_external_input_for_session = *suppress.turn_is_external_input_for_session;
        let mut turn_identity_for_panel = (*suppress.turn_identity_for_panel).clone();
        let mut streaming_suppressed_by_recent_stop = *suppress.streaming_suppressed_by_recent_stop;
        let mut streaming_suppressed_by_missing_inflight =
            *suppress.streaming_suppressed_by_missing_inflight;
        let mut active_stream_inflight_reacquire_logged =
            *suppress.active_stream_inflight_reacquire_logged;

        macro_rules! commit_streaming_status_tick_state {
            () => {{
                *render.last_status_update = last_status_update;
                *render.spin_idx = spin_idx;
                *render.placeholder_msg_id = placeholder_msg_id;
                *render.placeholder_from_restored_inflight = placeholder_from_restored_inflight;
                *render.last_edit_text = last_edit_text;
                *render.response_sent_offset = response_sent_offset;
                *render.watcher_streaming_rollover_frozen_msg_ids =
                    watcher_streaming_rollover_frozen_msg_ids;
                *panel.status_panel_msg_id = status_panel_msg_id;
                *panel.last_status_panel_text = last_status_panel_text;
                *suppress.turn_is_external_input_for_session = turn_is_external_input_for_session;
                *suppress.turn_identity_for_panel = turn_identity_for_panel;
                *suppress.streaming_suppressed_by_recent_stop = streaming_suppressed_by_recent_stop;
                *suppress.streaming_suppressed_by_missing_inflight =
                    streaming_suppressed_by_missing_inflight;
                *suppress.active_stream_inflight_reacquire_logged =
                    active_stream_inflight_reacquire_logged;
            }};
        }

        let indicator = SPINNER[spin_idx % SPINNER.len()];
        spin_idx += 1;

        let tick_placeholder_reclaim = watcher_should_reclaim_orphan_turn_placeholder(
            turn_is_external_input_for_session,
            placeholder_msg_id,
            !full_response.trim().is_empty(),
            &last_edit_text,
        );
        if turn_is_external_input_for_session
            && (status_panel_msg_id.is_some() || tick_placeholder_reclaim)
            && watcher_external_input_turn_abandoned(
                &watcher_provider,
                channel_id,
                &tmux_session_name,
                &output_path,
                data_start_offset,
                turn_identity_for_panel.as_ref(),
                ctx.host,
            )
        {
            cleanup_orphan_external_input_status_panel(
                &http,
                &shared,
                channel_id,
                &mut status_panel_msg_id,
                &watcher_provider,
                &tmux_session_name,
                turn_is_external_input_for_session,
            )
            .await;
            if tick_placeholder_reclaim {
                reclaim_orphan_external_input_placeholder(
                    &http,
                    &shared,
                    channel_id,
                    &mut placeholder_msg_id,
                    &mut placeholder_from_restored_inflight,
                    &mut last_edit_text,
                    &watcher_provider,
                    &tmux_session_name,
                )
                .await;
            }
        }

        // Persist every throttled parsed snapshot, even without a Discord edit: a
        // long tool hold must not leave the durable row at its initial empty state.
        // Silent turns suppress rendering, not durable state; the helper validates
        // complete turn identity under the sidecar lock to block stale overwrites.
        let progress_outcome = {
            #[cfg(any(test, feature = "test-support"))]
            crate::services::discord::inflight::o_seed_observation::record_event(
                watcher_provider,
                channel_id.get(),
                "stream_progress_call",
            );
            persist_watcher_stream_progress(
                &watcher_provider,
                channel_id,
                &tmux_session_name,
                turn_identity_for_panel.as_ref(),
                placeholder_msg_id,
                &full_response,
                response_sent_offset,
                tool_state.current_tool_line.as_deref(),
                tool_state.prev_tool_status.as_deref(),
                task_notification_kind,
                tool_state.any_tool_used,
                tool_state.has_post_tool_text,
                &watcher_streaming_rollover_frozen_msg_ids,
            )
        };
        // #5191: the locked writer rejected this frame because the pinned owner's
        // row is already terminal-committed. Suppress this tick's preview/status
        // writes, but only AFTER the pre-existing cleanup paths below have run.
        let terminal_progress_rejected = progress_outcome
            == crate::services::discord::inflight::WatcherProgressOutcome::TerminalAlreadyCommitted;

        // Headless silent trigger (metadata.silent=true): skip both
        // status-panel and streaming-chunk edits to keep the channel
        // at zero bytes for the assistant turn.
        let (streaming_silent_turn, census_source) =
            legacy_state::streaming_source(ctx, turn_identity_for_panel.as_ref());
        if streaming_silent_turn {
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::ContinueStreamingLoop;
        }

        if !terminal_progress_rejected {
            last_status_panel_text = existing_panel_update::update_existing_panel(
                ctx,
                &turn,
                &turn_identity_for_panel,
                status_panel_msg_id,
                last_status_panel_text,
            )
            .await;
        }

        let has_assistant_response_for_streaming = !full_response.trim().is_empty();
        let bridge_committed_range =
            crate::services::discord::outbound::delivery_frontier_probe::delivered_frontier_current_generation(
                &watcher_provider,
                channel_id,
                &tmux_session_name,
                Some(current_offset),
            )
            .map(|commit| commit.range);
        if watcher_should_suppress_streaming_after_bridge_delivery(
            turn_delivered.load(Ordering::Relaxed),
            has_assistant_response_for_streaming,
            (data_start_offset, current_offset),
            bridge_committed_range,
        ) {
            if let Some(msg_id) = placeholder_msg_id {
                if watcher_should_delete_suppressed_placeholder(placeholder_from_restored_inflight)
                {
                    let outcome = delete_nonterminal_placeholder(
                        &http,
                        channel_id,
                        &shared,
                        &watcher_provider,
                        &tmux_session_name,
                        msg_id,
                        "watcher_streaming_bridge_delivered_cleanup",
                    )
                    .await;
                    if outcome.is_committed() {
                        placeholder_msg_id = None;
                        placeholder_from_restored_inflight = false;
                        last_edit_text.clear();
                    }
                } else {
                    // This placeholder id came from the active inflight row.
                    // In status-panel-v2 bridge-owned delivery, the bridge
                    // edits that exact message into the final response. The
                    // watcher must drop local ownership without deleting it.
                    placeholder_msg_id = None;
                    placeholder_from_restored_inflight = false;
                    last_edit_text.clear();
                }
            }
            if !streaming_suppressed_by_recent_stop {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] 🛑 watcher: suppressed streaming placeholder output for channel {} after bridge delivered turn (tmux={}, range {}..{})",
                    channel_id.get(),
                    tmux_session_name,
                    data_start_offset,
                    current_offset
                );
                streaming_suppressed_by_recent_stop = true;
            }
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::ContinueStreamingLoop;
        }
        let recent_stop_for_streaming = if has_assistant_response_for_streaming {
            recent_turn_stop_for_watcher_range(channel_id, &tmux_session_name, data_start_offset)
        } else {
            None
        };
        let inflight_missing_for_streaming = legacy_state::inflight_missing_for_streaming(ctx);
        // #3107: lazy pane-capture probe — only when inflight is
        // missing (expensive signal stays off the hot path).
        let pane_actively_streaming_for_streaming = inflight_missing_for_streaming
            && !crate::services::tui_o::turn_mode::transcript_turns(channel_id.get())
            && watcher_pane_actively_streaming(&tmux_session_name, ctx.host);
        if inflight_missing_for_streaming && pane_actively_streaming_for_streaming {
            // #3107 self-heal: pane live but inflight cleared mid-turn —
            // re-establish a watcher-owned inflight (idempotent + 1-shot log).
            let reacquired = reacquire_under_transition(&shared, channel_id, || {
                reacquire_watcher_inflight_for_active_stream(
                    &watcher_provider,
                    channel_id,
                    &tmux_session_name,
                    &output_path,
                    data_start_offset,
                    status_panel_msg_id,
                    placeholder_msg_id,
                    // #3107 (P2#3, F3): thread the #3099 hourglass anchor
                    // (captured before `restored_turn` was `.take()`n) so a
                    // mid-stream inflight loss keeps the `⏳ → ✅` cleanup anchor.
                    restored_injected_prompt_message_id,
                )
            });
            if reacquired && !active_stream_inflight_reacquire_logged {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] 🩹 watcher: re-acquired watcher-owned inflight for actively-streaming pane that lost its inflight (channel {}, tmux={}, range {}..{})",
                    channel_id.get(),
                    tmux_session_name,
                    data_start_offset,
                    current_offset
                );
                active_stream_inflight_reacquire_logged = true;
            }
        }
        #[cfg(all(any(test, feature = "test-support"), unix))]
        crate::services::tui_o::turn_mode::test_tick::completed(channel_id.get());
        if should_skip_streaming_placeholder_without_inflight(
            inflight_missing_for_streaming,
            pane_actively_streaming_for_streaming,
        ) {
            if !streaming_suppressed_by_missing_inflight {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::warn!(
                    "  [{ts}] 🛑 watcher: suppressed streaming placeholder edit for channel {} because inflight state is missing (tmux={}, range {}..{})",
                    channel_id.get(),
                    tmux_session_name,
                    data_start_offset,
                    current_offset
                );
                streaming_suppressed_by_missing_inflight = true;
            }
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::ContinueStreamingLoop;
        }
        if should_suppress_streaming_placeholder_after_recent_stop(
            has_assistant_response_for_streaming,
            inflight_missing_for_streaming,
            recent_stop_for_streaming.is_some(),
        ) {
            if let Some(msg_id) = placeholder_msg_id {
                if watcher_should_delete_suppressed_placeholder(placeholder_from_restored_inflight)
                {
                    let outcome = delete_nonterminal_placeholder(
                        &http,
                        channel_id,
                        &shared,
                        &watcher_provider,
                        &tmux_session_name,
                        msg_id,
                        "watcher_streaming_recent_stop_cleanup",
                    )
                    .await;
                    if outcome.is_committed() {
                        placeholder_msg_id = None;
                        placeholder_from_restored_inflight = false;
                        last_edit_text.clear();
                    }
                } else {
                    placeholder_msg_id = None;
                    placeholder_from_restored_inflight = false;
                    last_edit_text.clear();
                }
            }
            if !streaming_suppressed_by_recent_stop {
                if let Some(stop) = recent_stop_for_streaming {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] 🛑 watcher: suppressed streaming placeholder output for channel {} after recent turn stop ({}, tmux={}, range {}..{})",
                        channel_id.get(),
                        stop.reason,
                        tmux_session_name,
                        data_start_offset,
                        current_offset
                    );
                }
                streaming_suppressed_by_recent_stop = true;
            }
            // #3003: the stopped-turn panel reclaim now runs at the
            // single chokepoint at the top of this interval block, before
            // this recent-stop `continue` and the inflight-missing guard
            // can bypass it.
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::ContinueStreamingLoop;
        }
        // #5191: the pinned owner's row is terminal-committed. Every pre-existing
        // cleanup/suppression path above kept its effects; stop before any
        // further preview or status POST/PATCH for a trailing body.
        if terminal_progress_rejected {
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::ContinueStreamingLoop;
        }

        // Adopt a persisted panel when visible streaming work arrives. In the
        // two-message layout, wait for the answer placeholder before adoption.
        let has_visible_streaming_work = !full_response
            .get(response_sent_offset..)
            .unwrap_or("")
            .trim()
            .is_empty()
            || watcher_should_render_status_only_placeholder(
                placeholder_msg_id.is_some(),
                tool_state.current_tool_line.as_deref(),
                task_notification_kind,
            );
        if status_panel_msg_id.is_none()
            && has_visible_streaming_work
            && (!shared.ui.two_message_panel_enabled || placeholder_msg_id.is_some())
        {
            let inflight_for_panel = crate::services::discord::inflight::load_inflight_state(
                &watcher_provider,
                channel_id.get(),
            );
            let persisted_panel_msg_id = watcher_persisted_status_panel_msg_id(
                inflight_for_panel.as_ref(),
                &tmux_session_name,
            );
            // Keep the broader panel eligibility (including monitor/self-paced
            // turns) for orphan cleanup. The lease/⏳-anchor sites use the
            // narrower external-input predicate.
            let panel_eligible_turn = watcher_inflight_is_panel_eligible_for_session(
                inflight_for_panel.as_ref(),
                &tmux_session_name,
            );
            if panel_eligible_turn {
                turn_is_external_input_for_session = true;
                // #3003 P2: if startup predated inflight creation,
                // capture identity now so abandon detects replacement.
                if turn_identity_for_panel.is_none() {
                    turn_identity_for_panel = inflight_for_panel
                        .as_ref()
                        .filter(|state| {
                            state.tmux_session_name.as_deref() == Some(tmux_session_name.as_str())
                        })
                        .map(crate::services::discord::inflight::InflightTurnIdentity::from_state);
                }
            }
            if let Some(persisted) = persisted_panel_msg_id {
                // Restart-safe adoption: the panel already exists and was
                // persisted on this turn's inflight; reuse it instead of
                // publishing a duplicate (#3003 codex P2). Synthetic headless
                // ids are already filtered by the persisted helper.
                status_panel_msg_id = Some(persisted);
            }
        }

        // Withhold Legacy body writes for O ownership or unresolved selected identities. Only a
        // write that shows unsent assistant text claims the channel, as it is sent.
        let body_claim = BodyClaim::tmux(channel_id.get(), Some(&tmux_session_name))
            .for_turn(first_nonce.as_deref())
            .for_source(Some(&output_path));
        if body_claim
            .peek_o_owns_tui_output_for_channel()
            .unwrap_or(true)
        {
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::Fallthrough;
        }
        let banner_identity = turn_identity_for_panel.as_ref();
        let banner_user_msg_id = banner_identity
            .map(|identity| identity.user_msg_id)
            .unwrap_or(0);
        let banner_started_at = banner_identity.map(|identity| identity.started_at.as_str());
        let banner_turn_start_offset =
            banner_identity.and_then(|identity| identity.turn_start_offset);
        loop {
            let raw_current_portion = full_response.get(response_sent_offset..).unwrap_or("");
            if raw_current_portion.is_empty() {
                break;
            }

            let status_block = build_watcher_single_message_panel_status_block(
                &shared,
                channel_id,
                &watcher_provider,
                status_panel_started_at,
                indicator,
                tool_state.prev_tool_status.as_deref(),
                tool_state.current_tool_line.as_deref(),
                &full_response,
                status_panel_msg_id,
            );
            let Some(msg_id) = placeholder_msg_id else {
                break;
            };
            if watcher_streaming_rollover_should_skip(raw_current_portion) {
                break;
            }
            let Some((plan, raw_split_at)) = plan_watcher_streaming_rollover_with_session_banner(
                &shared,
                channel_id,
                &watcher_provider,
                banner_user_msg_id,
                banner_started_at,
                banner_turn_start_offset,
                response_sent_offset,
                raw_current_portion,
                &status_block,
            ) else {
                break;
            };
            let visible_status =
                crate::services::discord::footer_retirement::visible_anchor(&status_block);
            if !census_source
                .clone()
                .reason(crate::services::tui_o::channel_policy::ClaimReason::NoClaim)
                .scope(guard_rollover(
                    ctx,
                    msg_id,
                    raw_current_portion,
                    &plan.frozen_chunk,
                ))
                .await
            {
                break;
            }
            let freeze = || async {
                rate_limit_wait(&shared, channel_id).await;
                BodySource::inherited()
                    .observe(
                        BodySite::WatcherStreaming,
                        BodyOffer::Body,
                        crate::services::discord::http::edit_channel_message(
                            &http,
                            channel_id,
                            msg_id,
                            &plan.frozen_chunk,
                        ),
                    )
                    .await
            };
            let Ok(BodySend::Sent(frozen)) = census_source
                .clone()
                .scope(claim_then_send_at(
                    BodySite::WatcherStreaming,
                    Some(body_claim),
                    freeze,
                ))
                .await
            else {
                commit_streaming_status_tick_state!();
                return StreamingStatusTickOutcome::Fallthrough;
            };
            match frozen {
                Ok(_) => {
                    rate_limit_wait(&shared, channel_id).await;
                    match census_source
                        .clone()
                        .observe(
                            BodySite::WatcherStreaming,
                            BodyOffer::NonBody,
                            crate::services::discord::outbound::notification_policy::progress(
                                crate::services::discord::http::send_channel_message(
                                    &http,
                                    channel_id,
                                    visible_status,
                                ),
                            ),
                        )
                        .await
                    {
                        Ok(message) => {
                            // #3871: `msg_id` is now a FROZEN prefix — record it for terminal full-body dedup.
                            watcher_streaming_rollover_frozen_msg_ids.push(msg_id);
                            placeholder_msg_id = Some(message.id);
                            placeholder_from_restored_inflight = false;
                            response_sent_offset += raw_split_at;
                            last_edit_text = visible_status.to_string();
                            persist_watcher_stream_progress(
                                &watcher_provider,
                                channel_id,
                                &tmux_session_name,
                                turn_identity_for_panel.as_ref(),
                                placeholder_msg_id,
                                &full_response,
                                response_sent_offset,
                                tool_state.current_tool_line.as_deref(),
                                tool_state.prev_tool_status.as_deref(),
                                task_notification_kind,
                                tool_state.any_tool_used,
                                tool_state.has_post_tool_text,
                                &watcher_streaming_rollover_frozen_msg_ids,
                            );
                        }
                        Err(error) => {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::warn!(
                                "  [{ts}] ⚠ tmux rollover placeholder send failed in channel {}: {}",
                                channel_id.get(),
                                error
                            );
                            rate_limit_wait(&shared, channel_id).await;
                            if census_source
                                .clone()
                                .reason(
                                    crate::services::tui_o::channel_policy::ClaimReason::NoClaim,
                                )
                                .observe(
                                    BodySite::WatcherStreaming,
                                    BodyOffer::Body,
                                    crate::services::discord::http::edit_channel_message(
                                        &http,
                                        channel_id,
                                        msg_id,
                                        &plan.display_snapshot,
                                    ),
                                )
                                .await
                                .is_ok()
                            {
                                last_edit_text = plan.display_snapshot;
                            }
                            break;
                        }
                    }
                }
                Err(error) => {
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::warn!(
                        "  [{ts}] ⚠ tmux rollover freeze failed for msg {} in channel {}: {}",
                        msg_id.get(),
                        channel_id.get(),
                        error
                    );
                    break;
                }
            }
        }

        let status_block = build_watcher_single_message_panel_status_block(
            &shared,
            channel_id,
            &watcher_provider,
            status_panel_started_at,
            indicator,
            tool_state.prev_tool_status.as_deref(),
            tool_state.current_tool_line.as_deref(),
            &full_response,
            status_panel_msg_id,
        );
        let raw_current_portion = full_response.get(response_sent_offset..).unwrap_or("");
        if raw_current_portion.trim().is_empty()
            && !watcher_should_render_status_only_placeholder(
                placeholder_msg_id.is_some(),
                tool_state.current_tool_line.as_deref(),
                task_notification_kind,
            )
        {
            commit_streaming_status_tick_state!();
            return StreamingStatusTickOutcome::ContinueStreamingLoop;
        }
        let mut display_text = build_watcher_streaming_edit_text_with_session_banner(
            &shared,
            channel_id,
            &watcher_provider,
            banner_user_msg_id,
            banner_started_at,
            banner_turn_start_offset,
            response_sent_offset,
            raw_current_portion,
            &status_block,
        );
        if guard_streaming_frame(&watcher_provider, raw_current_portion, &mut display_text)
            && crate::services::discord::single_message_panel::streaming_footer_text_changed(
                single_message_panel_footer_mode,
                &last_edit_text,
                &display_text,
            )
        {
            let write = || async {
                match placeholder_msg_id {
                    Some(msg_id) => {
                        rate_limit_wait(&shared, channel_id).await;
                        let edit = BodySource::inherited().observe(
                            BodySite::WatcherStreaming,
                            BodyOffer::body(!raw_current_portion.trim().is_empty()),
                            edit_channel_message(&http, channel_id, msg_id, &display_text),
                        );
                        edit.await.ok().map(|_| msg_id)
                    }
                    None => BodySource::inherited()
                        .observe(
                            BodySite::WatcherStreaming,
                            BodyOffer::body(!raw_current_portion.trim().is_empty()),
                            send_channel_message(&http, channel_id, &display_text),
                        )
                        .await
                        .ok()
                        .map(|msg| msg.id),
                }
            };
            let claim = (!raw_current_portion.trim().is_empty()).then_some(body_claim);
            let Ok(BodySend::Sent(written)) = census_source
                .clone()
                .scope(claim_then_send_at(BodySite::WatcherStreaming, claim, write))
                .await
            else {
                commit_streaming_status_tick_state!();
                return StreamingStatusTickOutcome::Fallthrough;
            };
            if placeholder_msg_id.is_none() && written.is_some() {
                placeholder_msg_id = written;
                placeholder_from_restored_inflight = false;
            }
            let edit_committed = written.is_some();
            if edit_committed {
                last_edit_text = display_text;
                persist_watcher_stream_progress(
                    &watcher_provider,
                    channel_id,
                    &tmux_session_name,
                    turn_identity_for_panel.as_ref(),
                    placeholder_msg_id,
                    &full_response,
                    response_sent_offset,
                    tool_state.current_tool_line.as_deref(),
                    tool_state.prev_tool_status.as_deref(),
                    task_notification_kind,
                    tool_state.any_tool_used,
                    tool_state.has_post_tool_text,
                    &watcher_streaming_rollover_frozen_msg_ids,
                );
            }
        }
        commit_streaming_status_tick_state!();
    }

    StreamingStatusTickOutcome::Fallthrough
}
