//! #4230 S5 terminal outcome delivery for `turn_bridge::spawn_turn_bridge`.
//!
//! Moved from the post-finalizer terminal delivery block of `spawn_turn_bridge`:
//! cancel/prompt-too-long/recovery/empty-response delivery, bridge terminal
//! delivery lease commits, terminal-controller cutover,
//! TUI completion gate, dispatch completion/fail, watcher-delivered mark,
//! `tv_done`, and terminal status readiness.
use super::output_lifecycle::BridgeOutputOwner;
use super::stream_tick::{
    LongRunningPlaceholderActive, PendingLongRunningOpenAfterStateSave,
    PendingLongRunningRetargetAfterStateSave,
};
use super::streaming_edit_text::bridge_claude_tui_followup_busy_readiness_timeout;
use super::{streaming_edit_text::TuiErrorClassification, *};
use crate::services::discord::outbound::body_census::{BodyOffer, BodySource};
use crate::services::tui_o::cutover::{self, BodySite};
use busy_followup_retry::{apply_busy_requeue_if_pending, handle_empty_response_and_busy_requeue};
use cancel_prompt_replace::{
    CancelPromptReplaceContext, CancelPromptReplaceMessage, CancelPromptReplaceOutcome,
    CancelPromptReplaceState, handle_cancel_prompt_replace,
};
pub use contracts::{
    TerminalOutcomeDeliveryContext, TerminalOutcomeDeliveryOutcome, TerminalOutcomeDeliveryOutput,
    TerminalOutcomeDeliveryState,
};
use delivery_epilogue::{
    DeliveryEpilogueContext, DeliveryEpilogueMessage, DeliveryEpilogueState,
    handle_delivery_epilogue,
};
use empty_response_recovery::{
    EmptyResponseRecoveryContext, EmptyResponseRecoveryMessage, EmptyResponseRecoveryState,
};
#[cfg(any(test, feature = "test-support"))]
pub use foreign_terminal_handoff::custody_test_adapter;
use recovery_retry::{
    RecoveryRetryContext, RecoveryRetryMessage, RecoveryRetryOutcome, RecoveryRetryState,
    handle_recovery_retry,
};
use std::sync::Arc;
#[cfg(unix)]
pub(super) use stream_loop::types::PinnedTerminalTransport;

mod busy_followup_retry;
mod cancel_prompt_replace;
mod completion_proof;
mod contracts;
mod delivery_epilogue;
pub use delivery_epilogue::NoVisibleResultLease;
#[cfg(any(test, feature = "test-support"))]
pub mod delivery_epilogue_test_support;
#[cfg(test)]
pub(in crate::services::discord) mod delivery_epilogue_tests;
pub mod empty_response_recovery;
mod foreign_terminal_handoff;
pub(in crate::services::discord) use foreign_terminal_handoff::resume as resume_foreign_terminal_custody;
mod prompt_too_long_guidance;
mod queue_retry_silence;
mod recovery_retry;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod recovery_retry_guard_test_support;
pub(super) mod rowless_receipt;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod rowless_receipt_test_support;

use crate::services::discord::session_banner::DiscordTurnSessionBanner;
use terminal_controller_cutover::{bridge_body_claim, bridge_o_body_peek_decision};

const TERMINAL_DELIVERY_LOG_TARGET: &str = module_path!();
const ANCHORLESS_RECOVERY_NOTICE: &str = "↻ 세션 복구 중... 잠시 후 자동으로 이어갑니다.";

fn record_delivered_input(provider: &ProviderKind, channel: ChannelId, input: &InflightTurnState) {
    if input.user_msg_id == 0
        || super::super::is_synthetic_headless_message_id_raw(input.user_msg_id)
    {
        return;
    }
    super::super::outbound::completed_turn_ledger::append_completed_episode(
        provider,
        channel.get(),
        input.user_msg_id,
        input
            .turn_nonce
            .as_deref()
            .filter(|nonce| !nonce.is_empty()),
    );
}

pub async fn run_terminal_outcome_delivery(
    ctx: TerminalOutcomeDeliveryContext,
    mut state: TerminalOutcomeDeliveryState,
) -> TerminalOutcomeDeliveryOutput {
    crate::services::tui_o::cutover::wait_codex_first(
        ctx.channel_id.get(),
        state.cancel_token.turn_nonce(),
    )
    .await;
    let awaiting_takeover = false;
    #[cfg(unix)]
    let awaiting_takeover =
        if !ctx.cancelled && !ctx.transport_error && !ctx.is_prompt_too_long && !ctx.recovery_retry
        {
            let mut captured = state.inflight_state.clone();
            captured.full_response = state.full_response.clone();
            let waiting = state.provider == ProviderKind::Claude
                && !captured.full_response.trim().is_empty()
                && cutover::claude_thread::awaiting_takeover(
                    ctx.channel_id.get(),
                    captured.tmux_session_name.as_deref(),
                    captured.output_path.as_deref(),
                )
                .await;
            super::super::outbound::completed_turn_ledger::o_pending::capture(
                &state.provider,
                &captured,
            )
            .await;
            waiting
        } else {
            awaiting_takeover
        };
    let claude_tui_followup_busy_readiness_timeout =
        bridge_claude_tui_followup_busy_readiness_timeout(
            &state.provider,
            state.inflight_state.runtime_kind,
            ctx.tui_error_classification,
        ) || completion_proof::waiting(&state.inflight_state).is_some();
    let mut body_held_for_child_writer = false;
    let (receipt_disposition, mut preserve_inflight_for_cleanup_retry, mut terminal_outcome) =
        foreign_terminal_handoff::prepare_receipt_disposition(
            &ctx,
            &mut state,
            claude_tui_followup_busy_readiness_timeout,
        )
        .await;
    let already_receipted =
        receipt_disposition == rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered;
    let may_publish = receipt_disposition == rowless_receipt::TerminalReceiptDisposition::Continue;
    let (channel_id, user_msg_id) = (ctx.channel_id, ctx.user_msg_id);
    let (current_msg_id, status_panel_msg_id) = (ctx.current_msg_id, ctx.status_panel_msg_id);
    let (cancelled, transport_error) = (ctx.cancelled, ctx.transport_error);
    let (recovery_retry, rx_disconnected) = (ctx.recovery_retry, ctx.rx_disconnected);
    let tmux_last_offset = ctx.tmux_last_offset;
    let watcher_owner_channel_id = ctx.watcher_owner_channel_id;
    let bridge_relay_delegated_to_watcher = ctx.bridge_relay_delegated_to_watcher;
    let bridge_output_owner = ctx.bridge_output_owner;
    let should_complete_work_dispatch_after_delivery =
        ctx.should_complete_work_dispatch_after_delivery;
    let should_fail_dispatch_after_delivery = ctx.should_fail_dispatch_after_delivery;
    let can_deliver_directly = state.gateway.can_deliver_directly();
    let single_message_panel_footer_mode = ctx.single_message_panel_footer_mode;
    let is_prompt_too_long = ctx.is_prompt_too_long;
    let claude_tui_followup_pre_submit_requeue_candidate =
        ctx.claude_tui_followup_pre_submit_requeue_candidate;
    let tui_error_classification = ctx.tui_error_classification;
    let had_prior_session_id_at_turn_start = ctx.had_prior_session_id_at_turn_start;
    let session_handshake_seen = ctx.session_handshake_seen;
    let turn_start = ctx.turn_start;
    let busy_attempt_cost = ctx.busy_attempt_cost;
    #[cfg(unix)]
    let bridge_tui_gate_outcome_early = ctx.bridge_tui_gate_outcome_early;

    let (shared_owned, gateway) = (state.shared_owned, state.gateway);
    let (provider, cancel_token) = (state.provider, state.cancel_token);
    let turn_id = state.turn_id;
    let user_text_owned = state.user_text_owned;
    let adk_session_key = state.adk_session_key;
    let adk_cwd = state.adk_cwd;
    let dispatch_id = state.dispatch_id;
    let mut new_session_id = state.new_session_id;
    let mut new_raw_provider_session_id = state.new_raw_provider_session_id;
    let mut full_response = state.full_response;
    let mut active_background_child_session_ids = state.active_background_child_session_ids;
    let mut pending_long_running_open_after_state_save =
        state.pending_long_running_open_after_state_save;
    let mut pending_long_running_retarget_after_state_save =
        state.pending_long_running_retarget_after_state_save;
    let mut long_running_placeholder_active = state.long_running_placeholder_active;
    let mut inflight_state = state.inflight_state;
    let census_source = BodySource::from_state(&inflight_state);
    let admitted = ctx.codex_tui_terminal_range.as_ref();
    let mut api_friction_reports = state.api_friction_reports;
    let review_dispatch_warning = state.review_dispatch_warning;
    let last_edit_text = state.last_edit_text;
    let mut terminal_empty_response_notice = state.terminal_empty_response_notice;
    let mut terminal_full_replay_cleanup_msg_ids = state.terminal_full_replay_cleanup_msg_ids;
    let mut resume_failure_detected = state.resume_failure_detected;
    let mut response_sent_offset = state.response_sent_offset;

    // #3041 P1-2 (codex P1-2 R3): set ONLY on a delivery-lease `Skip`, where
    // the live HOLDER (the watcher) — a different actor sharing the same
    // per-channel `DeliveryLeaseCell` — owns this turn's delivery AND its
    // inflight lifecycle (the watcher CLEARS inflight on its own success).
    // Distinct from the bridge-owned `preserve_inflight_for_cleanup_retry`
    // sites (EditFailed, PG-cancel-fail, replace-not-committed, send/enqueue
    // failure, TUI quiescence timeout) where the BRIDGE still owns the row
    // and its epilogue `save_inflight_state` is load-bearing. On a Skip the
    // bridge must NOT blindly rewrite inflight: the holder may have already
    // cleared it on success, and a blind re-save would resurrect a STALE
    // inflight row for an already-delivered turn (recovery sees it as
    // delivered and returns without clearing → permanent stale leak). The
    // epilogue's save is therefore made IDENTITY-GUARDED on a Skip
    // (`save_inflight_state_if_identity_unchanged`): it only rewrites if the
    // on-disk row STILL matches this turn's identity, so a watcher-clear
    // (file gone) or a newer turn (identity mismatch) no-ops instead of
    // resurrecting. When the holder FAILS (does not clear), the row is still
    // present + matching, so the bridge refreshes it and retry survives.
    let mut bridge_skip_holder_owns_inflight = false;
    let (mut claude_tui_busy_requeue_pending, mut auto_retry) = (false, AutoRetry::default());
    let mut busy_requeue_outcome = None;
    let (mut terminal_delivery_committed, mut terminal_body_visible) = (false, false);
    let mut provider_failure = false;
    let mut status_panel_terminal_committed = false;
    let mut completion_footer_terminal_text: Option<String> = None;
    // #2161 (Codex round-2 H1): hoisted into the outer scope so the
    // bridge can run the TUI completion gate BEFORE dispatch completion
    // and reuse the same outcome for the visible status-panel emit
    // below. Default is "emit" for paths that don't reach the gate
    // (e.g. cancelled, prompt_too_long, transport_error) and for
    // non-unix targets where the tmux module is configured out.
    #[allow(unused_mut)]
    let mut bridge_should_emit_completion = true;
    let inflight_generation = inflight_state.born_generation;

    if may_publish
        && !(admitted.is_some() && inflight_state.requires_pinned_terminal_recovery())
        && !bridge_output_owner
            .map(|owner| owner.skips_bridge_spinner_cleanup())
            .unwrap_or(false)
        && let Some(user_msg_id) = user_msg_id
    {
        tv_clear(
            &shared_owned,
            channel_id,
            user_msg_id,
            inflight_generation,
            "bridge_spinner_cleanup",
        )
        .await;
    }

    if may_publish && recovery_retry && !cancelled && !inflight_state.warn_replay_held(channel_id) {
        let outcome = handle_recovery_retry(
            RecoveryRetryMessage::SessionDiedDuringRecovery,
            RecoveryRetryContext {
                shared_owned: &shared_owned,
                gateway: &gateway,
                cancel_token: &cancel_token,
                channel_id,
                user_msg_id,
                current_msg_id,
                adk_session_key: &adk_session_key,
                user_text_owned: &user_text_owned,
            },
            RecoveryRetryState {
                full_response: &mut full_response,
                new_session_id: &mut new_session_id,
                new_raw_provider_session_id: &mut new_raw_provider_session_id,
                inflight_state: &mut inflight_state,
                auto_retry: &mut auto_retry,
            },
        )
        .await;
        match outcome {
            RecoveryRetryOutcome::Continue => {}
        }
    }

    let mut epilogue_response = None;
    if already_receipted {
        (terminal_delivery_committed, terminal_body_visible) = (true, true);
        epilogue_response = Some(full_response.clone());
    } else if !may_publish {
        bridge_should_emit_completion = false;
    } else if tui_error_classification.input_not_submitted() {
        // Settle this attempt's chrome without claiming an answer or invoking empty recovery.
        bridge_should_emit_completion = false;
        if let Some(placeholder) =
            super::super::inflight::opt_message_id(inflight_state.current_msg_id)
                .filter(|id| id.get() != inflight_state.user_msg_id)
        {
            let _ = gateway.delete_message(channel_id, placeholder).await;
        }
    } else if cancelled || is_prompt_too_long {
        let message = if cancelled {
            CancelPromptReplaceMessage::Cancelled
        } else {
            CancelPromptReplaceMessage::PromptTooLong
        };
        let outcome = handle_cancel_prompt_replace(
            message,
            CancelPromptReplaceContext {
                shared_owned: &shared_owned,
                gateway: &gateway,
                provider: &provider,
                cancel_token: &cancel_token,
                channel_id,
                user_msg_id,
                current_msg_id,
                dispatch_id: &dispatch_id,
                adk_session_key: &adk_session_key,
                turn_id: &turn_id,
                watcher_owner_channel_id,
                tmux_last_offset,
                response_sent_offset,
                inflight_generation,
            },
            CancelPromptReplaceState {
                full_response: &mut full_response,
                active_background_child_session_ids: &mut active_background_child_session_ids,
                pending_long_running_open_after_state_save:
                    &mut pending_long_running_open_after_state_save,
                pending_long_running_retarget_after_state_save:
                    &mut pending_long_running_retarget_after_state_save,
                long_running_placeholder_active: &mut long_running_placeholder_active,
                inflight_state: &mut inflight_state,
                preserve_inflight_for_cleanup_retry: &mut preserve_inflight_for_cleanup_retry,
                bridge_skip_holder_owns_inflight: &mut bridge_skip_holder_owns_inflight,
                status_panel_terminal_committed: &mut status_panel_terminal_committed,
            },
        )
        .await;
        match outcome {
            CancelPromptReplaceOutcome::Continue => {}
        }
    } else if bridge_output_owner.is_none()
        && !transport_error
        && !resume_failure_detected
        && !recovery_retry
        && !ctx.transcript_terminal_error
        && inflight_state.routine_presentation.quiet(&full_response)
        // A body that was not held is hidden only where nothing streamed and O does not own it.
        && (inflight_state.routine_presentation.holds_body()
            || (!can_deliver_directly
                && bridge_o_body_peek_decision(channel_id, &inflight_state, false) == Ok(false)))
    {
        terminal_delivery_committed = delivery_epilogue::settle_no_visible_result(
            &shared_owned,
            watcher_owner_channel_id,
            &inflight_state,
            tmux_last_offset,
        );
        preserve_inflight_for_cleanup_retry |= !terminal_delivery_committed;
        bridge_skip_holder_owns_inflight = !terminal_delivery_committed;
        epilogue_response = Some(String::new());
    } else if let Some(owner) = bridge_output_owner {
        foreign_terminal_handoff::handle_known_owner(
            owner,
            &ctx,
            &shared_owned,
            &gateway,
            &provider,
            &inflight_state,
        )
        .await;
    } else {
        queue_retry_silence::apply(
            claude_tui_followup_pre_submit_requeue_candidate,
            claude_tui_followup_busy_readiness_timeout,
            &mut full_response,
            &mut inflight_state,
        );
        // Check for stale resume failure BEFORE any other response handling.
        // This path is driven by explicit error/result events, not assistant text.
        let empty_response_recovery_message = if resume_failure_detected {
            EmptyResponseRecoveryMessage::ResumeFailureAlreadyHandled
        } else {
            EmptyResponseRecoveryMessage::InspectEmptyResponse
        };
        if resume_failure_detected {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ Resume failed (error in response), clearing session_id (channel {})",
                channel_id
            );
            retry_state::retry_stale_resume(
                retry_state::StaleRetry {
                    shared: &shared_owned,
                    gateway: &gateway,
                    cancel_token: &cancel_token,
                    channel_id,
                    user_msg_id,
                    adk_session_key: adk_session_key.as_deref(),
                    user_text: &user_text_owned,
                    reason: "resume failed in response output",
                },
                retry_state::StaleRetryState {
                    full_response: &mut full_response,
                    new_session_id: &mut new_session_id,
                    new_raw_provider_session_id: &mut new_raw_provider_session_id,
                    inflight_state: &mut inflight_state,
                    auto_retry: &mut auto_retry,
                },
            )
            .await;
        }

        let (
            mut delivery_response,
            spoken_delivery_response,
            resume_retry_queued,
            silent_turn_handled,
        ) = handle_empty_response_and_busy_requeue(
            empty_response_recovery_message,
            EmptyResponseRecoveryContext {
                shared_owned: &shared_owned,
                gateway: &gateway,
                cancel_token: &cancel_token,
                channel_id,
                user_msg_id,
                adk_session_key: &adk_session_key,
                user_text_owned: &user_text_owned,
                had_prior_session_id_at_turn_start,
                session_handshake_seen,
                claude_tui_followup_busy_readiness_timeout,
                rx_disconnected,
                turn_start,
                review_dispatch_warning: &review_dispatch_warning,
                watcher_owner_channel_id,
                tmux_last_offset,
            },
            EmptyResponseRecoveryState {
                full_response: &mut full_response,
                new_session_id: &mut new_session_id,
                new_raw_provider_session_id: &mut new_raw_provider_session_id,
                inflight_state: &mut inflight_state,
                api_friction_reports: &mut api_friction_reports,
                terminal_empty_response_notice: &mut terminal_empty_response_notice,
                resume_failure_detected: &mut resume_failure_detected,
                response_sent_offset: &mut response_sent_offset,
                terminal_delivery_committed: &mut terminal_delivery_committed,
                terminal_body_visible: &mut terminal_body_visible,
                preserve_inflight_for_cleanup_retry: &mut preserve_inflight_for_cleanup_retry,
                bridge_skip_holder_owns_inflight: &mut bridge_skip_holder_owns_inflight,
                claude_tui_busy_requeue_pending: &mut claude_tui_busy_requeue_pending,
                auto_retry: &mut auto_retry,
            },
        )
        .await;
        // A queued retry of a turn with no anchor shows one continue notice, never a failure.
        if auto_retry.queued()
            && current_message_anchor::turn_mode_anchorless(channel_id, current_msg_id)
        {
            let notice = ANCHORLESS_RECOVERY_NOTICE.to_string();
            (terminal_empty_response_notice, delivery_response) = (Some(notice.clone()), notice);
        }
        // Recovery wrote `claude_tui_busy_requeue_pending` back through its state
        // borrow (now released), so the requeue re-borrows the shared locals here
        // sequentially — never aliased with the recovery call above.
        let attempt = followup_requeue::BusyAttempt {
            turn_id: turn_id.as_str(),
            cost: busy_attempt_cost,
        };
        busy_requeue_outcome = apply_busy_requeue_if_pending(
            claude_tui_busy_requeue_pending.then_some(attempt),
            &shared_owned,
            &provider,
            channel_id,
            &inflight_state,
            dispatch_id.as_deref(),
            adk_session_key.as_deref(),
            &mut delivery_response,
            &mut preserve_inflight_for_cleanup_retry,
        )
        .await;
        // Ownership is only read here; each Legacy arm below claims at its own transport.
        let direct = can_deliver_directly;
        let o_body_cut = bridge_o_body_peek_decision(channel_id, &inflight_state, direct);
        provider_failure = status_panel::provider_failure::is_provider_failure_turn(
            transport_error,
            resume_failure_detected,
            busy_requeue_outcome.is_some() || claude_tui_followup_pre_submit_requeue_candidate,
            inflight_state.silent_turn,
            &full_response,
        );
        // O posts native answers; the bridge still shows its failure and empty-response notices.
        // These notices are chrome and send without an answer claim.
        let o_notice = (provider_failure || terminal_empty_response_notice.is_some())
            && direct
            && o_body_cut == Ok(true);
        if o_notice && provider_failure {
            delivery_response = full_response.clone();
        }
        // An empty-response notice or TUI chrome is no answer, so it sends without a claim.
        let answerless =
            o_notice || no_answer(&full_response, response_sent_offset, &delivery_response);
        let preparation_wait = completion_proof::waiting(&inflight_state).is_some();
        let body_claim = (!answerless && !preparation_wait)
            .then(|| bridge_body_claim(channel_id, &inflight_state, direct));
        if preparation_wait {
            // The non-turn outbox owns the waiting notice; it commits no answer or footer.
        } else if o_body_cut.is_err() || silent_turn_handled {
            body_held_for_child_writer =
                o_body_cut == Err(cutover::IdentityError::ChildDeliveryHeld);
            preserve_inflight_for_cleanup_retry |=
                o_body_cut.is_err() && (!body_held_for_child_writer || awaiting_takeover);
        } else if delivery_response.trim().is_empty() {
            if empty_sink_commits_fully_consumed_response(&full_response, response_sent_offset) {
                if o_body_cut == Ok(true)
                    && optional_durable_current_msg_id_from_detached(current_msg_id).is_some()
                {
                    let _ = gateway.delete_message(channel_id, current_msg_id).await;
                }
                (terminal_delivery_committed, terminal_body_visible) = (true, true);
            } else if empty_sink_preserves_retry(
                &full_response,
                resume_retry_queued,
                response_sent_offset,
                channel_id,
            ) {
                preserve_inflight_for_cleanup_retry = true;
            } else {
                let notice = "↻ 세션 복구 중... 잠시 후 자동으로 이어갑니다.";
                let shown =
                    if current_message_anchor::turn_mode_anchorless(channel_id, current_msg_id) {
                        let event = "turn_bridge_session_recovery";
                        let anchorless = current_message_anchor::send_anchorless_notice;
                        anchorless(&shared_owned, channel_id, &inflight_state, notice, event)
                            .await
                            .is_some()
                    } else {
                        BodySource::inherited()
                            .observe(
                                BodySite::BridgeTerminal,
                                BodyOffer::NonBody,
                                TurnGateway::edit_message(
                                    gateway.as_ref(),
                                    channel_id,
                                    current_msg_id,
                                    notice,
                                ),
                            )
                            .await
                            .is_ok()
                    };
                if shown {
                    terminal_delivery_committed = true;
                    terminal_body_visible = true;
                }
            }
        } else {
            let banner = DiscordTurnSessionBanner::new_with_turn_key(
                shared_owned.as_ref(),
                channel_id,
                &provider,
                inflight_state.user_msg_id,
                Some(&inflight_state.started_at),
                inflight_state.turn_start_offset,
            );
            delivery_response = if inflight_state.routine_presentation.holds_body() {
                let presentation = &inflight_state.routine_presentation;
                banner.format_discord_body(presentation.final_body(&delivery_response))
            } else {
                banner.format_and_prefix(response_sent_offset == 0, &delivery_response)
            };
            if o_body_cut == Ok(true) && !o_notice {
                if optional_durable_current_msg_id_from_detached(current_msg_id).is_some() {
                    let _ = gateway.delete_message(channel_id, current_msg_id).await;
                }
                (terminal_delivery_committed, terminal_body_visible) = (true, true);
            } else if o_notice
                && current_message_anchor::turn_mode_anchorless(channel_id, current_msg_id)
            {
                // A turn with no anchor shows its notice as a reply; only that reply settles it.
                let anchorless = current_message_anchor::send_anchorless_notice;
                let event = "turn_bridge_o_notice";
                if anchorless(
                    &shared_owned,
                    channel_id,
                    &inflight_state,
                    &delivery_response,
                    event,
                )
                .await
                .is_some()
                {
                    (terminal_delivery_committed, terminal_body_visible) = (true, true);
                } else {
                    preserve_inflight_for_cleanup_retry = true;
                }
            } else if can_deliver_directly {
                // #5264 PR-B: the admitted latch narrows the PINNED receipt/frontier end
                // only. The legacy #3041 exclusion lease keeps the observed tmux end;
                // narrowing it made a non-admitted CodexTui turn shadow a real
                // [turn_start_offset, tmux_last_offset) to None, acquire no lease, and send
                // from the bridge while the watcher could take the same cell and range.
                let range_ends = contracts::terminal_range_ends(
                    &provider,
                    inflight_state.runtime_kind,
                    tmux_last_offset,
                    admitted,
                );
                // Order matters and is enforced by the type: `into_pinned` consumes, so the
                // exclusion-lease end must be read first. Swapping the two stops compiling.
                let tmux_last_offset = range_ends.exclusion_lease();
                let pinned_range_end = range_ends.into_pinned();
                let long = terminal_delivery_should_send_new_chunks(
                    can_deliver_directly,
                    &delivery_response,
                );
                let bridge_start = inflight_state.turn_start_offset.unwrap_or(0);
                let unowned_tui_answer =
                    !(answerless || provider_failure || terminal_empty_response_notice.is_some())
                        && inflight_state.is_confirmed_claude_or_codex_tui(channel_id.get());
                let mut pinned_handled = unowned_tui_answer
                    && (long
                        || (admitted.is_some()
                            && inflight_state.requires_pinned_terminal_recovery()));
                preserve_inflight_for_cleanup_retry |= pinned_handled;
                #[cfg(unix)]
                if !pinned_handled {
                    stream_loop::types::dispatch_pinned_terminal!(shared_owned gateway provider watcher_owner_channel_id inflight_state pinned_range_end admitted channel_id current_msg_id delivery_response bridge_start dispatch_id adk_session_key turn_id long full_response single_message_panel_footer_mode terminal_delivery_committed terminal_body_visible response_sent_offset completion_footer_terminal_text preserve_inflight_for_cleanup_retry bridge_skip_holder_owns_inflight pinned_handled terminal_outcome body_claim);
                }
                if !pinned_handled && long {
                    let bridge_end = tmux_last_offset.unwrap_or(0);
                    if terminal_controller_cutover::bridge_long_chunks_cutover_decision(
                        can_deliver_directly,
                        &delivery_response,
                        bridge_end > bridge_start,
                        true,
                    ) {
                        let bridge_turn = super::super::turn_finalizer::TurnKey::new(
                            watcher_owner_channel_id,
                            inflight_state.user_msg_id,
                            shared_owned.restart.current_generation,
                        );
                        let bridge_lease_key = bridge_delivery_lease_key_for_inflight(
                            watcher_owner_channel_id,
                            shared_owned.restart.current_generation,
                            &inflight_state,
                        );
                        let cell = shared_owned.delivery_lease(watcher_owner_channel_id);
                        census_source
                            .clone()
                            .scope(
                                terminal_controller_cutover::apply_bridge_long_chunks_controller(
                                    gateway.as_ref(),
                                    shared_owned.as_ref(),
                                    &provider,
                                    channel_id,
                                    watcher_owner_channel_id,
                                    inflight_state.tmux_session_name.as_deref(),
                                    &cell,
                                    &shared_owned.ui.placeholder_controller,
                                    current_msg_id,
                                    &delivery_response,
                                    &spoken_delivery_response,
                                    full_response.len(),
                                    bridge_turn,
                                    bridge_start,
                                    bridge_end,
                                    single_message_panel_footer_mode,
                                    dispatch_id.as_deref(),
                                    adk_session_key.as_deref(),
                                    Some(turn_id.as_str()),
                                    Some(bridge_lease_key.clone()),
                                    body_claim,
                                    terminal_controller_cutover::BridgeLongChunksLocals {
                                        terminal_delivery_committed:
                                            &mut terminal_delivery_committed,
                                        terminal_body_visible: &mut terminal_body_visible,
                                        completion_footer_terminal_text:
                                            &mut completion_footer_terminal_text,
                                        preserve_inflight_for_cleanup_retry:
                                            &mut preserve_inflight_for_cleanup_retry,
                                        bridge_skip_holder_owns_inflight:
                                            &mut bridge_skip_holder_owns_inflight,
                                        response_sent_offset: &mut response_sent_offset,
                                        inflight_response_sent_offset: &mut inflight_state
                                            .response_sent_offset,
                                    },
                                ),
                            )
                            .await;
                    } else {
                        let lease_acquire = bridge_delivery_lease_for_inflight(
                            shared_owned.as_ref(),
                            watcher_owner_channel_id,
                            shared_owned.restart.current_generation,
                            &inflight_state,
                            tmux_last_offset,
                        );
                        census_source
                            .clone()
                            .scope(
                                terminal_controller_cutover::apply_bridge_long_chunks_legacy(
                                    lease_acquire,
                                    gateway.as_ref(),
                                    shared_owned.as_ref(),
                                    &provider,
                                    channel_id,
                                    watcher_owner_channel_id,
                                    inflight_state.tmux_session_name.as_deref(),
                                    current_msg_id,
                                    &delivery_response,
                                    &spoken_delivery_response,
                                    full_response.len(),
                                    single_message_panel_footer_mode,
                                    dispatch_id.as_deref(),
                                    adk_session_key.as_deref(),
                                    Some(turn_id.as_str()),
                                    inflight_state.user_msg_id,
                                    body_claim,
                                    terminal_controller_cutover::BridgeLongChunksLocals {
                                        terminal_delivery_committed:
                                            &mut terminal_delivery_committed,
                                        terminal_body_visible: &mut terminal_body_visible,
                                        completion_footer_terminal_text:
                                            &mut completion_footer_terminal_text,
                                        preserve_inflight_for_cleanup_retry:
                                            &mut preserve_inflight_for_cleanup_retry,
                                        bridge_skip_holder_owns_inflight:
                                            &mut bridge_skip_holder_owns_inflight,
                                        response_sent_offset: &mut response_sent_offset,
                                        inflight_response_sent_offset: &mut inflight_state
                                            .response_sent_offset,
                                    },
                                ),
                            )
                            .await;
                    }
                } else if !pinned_handled {
                    // #3089 A5/#3998 S1-f2: route structurally eligible
                    // short-replace through the controller
                    // (`terminal_controller_cutover`).
                    let ordered_range = tmux_last_offset.is_some_and(|e| e > bridge_start);
                    let cutover_short_replace =
                        terminal_controller_cutover::bridge_short_replace_cutover_decision(
                            can_deliver_directly,
                            &delivery_response,
                            ordered_range,
                            true,
                        );
                    if cutover_short_replace {
                        let bridge_turn = super::super::turn_finalizer::TurnKey::new(
                            watcher_owner_channel_id,
                            inflight_state.user_msg_id,
                            shared_owned.restart.current_generation,
                        );
                        let bridge_lease_key = bridge_delivery_lease_key_for_inflight(
                            watcher_owner_channel_id,
                            shared_owned.restart.current_generation,
                            &inflight_state,
                        );
                        let cell = shared_owned.delivery_lease(watcher_owner_channel_id);
                        census_source
                            .clone()
                            .scope(
                                terminal_controller_cutover::apply_bridge_short_replace_controller(
                                    gateway.as_ref(),
                                    shared_owned.as_ref(),
                                    &provider,
                                    channel_id,
                                    watcher_owner_channel_id,
                                    inflight_state.tmux_session_name.as_deref(),
                                    &cell,
                                    &shared_owned.ui.placeholder_controller,
                                    current_msg_id,
                                    &delivery_response,
                                    &spoken_delivery_response,
                                    full_response.len(),
                                    bridge_turn,
                                    bridge_start,
                                    tmux_last_offset.unwrap_or(0),
                                    single_message_panel_footer_mode,
                                    dispatch_id.as_deref(),
                                    adk_session_key.as_deref(),
                                    Some(turn_id.as_str()),
                                    Some(bridge_lease_key.clone()),
                                    body_claim,
                                    terminal_controller_cutover::BridgeShortReplaceLocals {
                                        terminal_delivery_committed:
                                            &mut terminal_delivery_committed,
                                        terminal_body_visible: &mut terminal_body_visible,
                                        completion_footer_terminal_text:
                                            &mut completion_footer_terminal_text,
                                        preserve_inflight_for_cleanup_retry:
                                            &mut preserve_inflight_for_cleanup_retry,
                                        bridge_skip_holder_owns_inflight:
                                            &mut bridge_skip_holder_owns_inflight,
                                        inflight_response_sent_offset: &mut inflight_state
                                            .response_sent_offset,
                                    },
                                ),
                            )
                            .await;
                    } else {
                        // The shared delivery lease serializes the watcher and bridge; on
                        // Skip another holder owns this range, so nothing is delivered.
                        let lease_acquire =
                            match terminal_controller_cutover::bridge_terminal_lease_range(
                                Some((bridge_start, tmux_last_offset.unwrap_or(0))),
                                cutover_short_replace,
                            ) {
                                Some(_) => bridge_delivery_lease_for_inflight(
                                    shared_owned.as_ref(),
                                    watcher_owner_channel_id,
                                    shared_owned.restart.current_generation,
                                    &inflight_state,
                                    tmux_last_offset,
                                ),
                                None => BridgeLeaseAcquire::NoRange,
                            };
                        if matches!(lease_acquire, BridgeLeaseAcquire::Skip) {
                            let ts = chrono::Local::now().format("%H:%M:%S");
                            tracing::info!(
                                channel_id = channel_id.get(),
                                "  [{ts}] 🌉 #3041 B2: delivery lease held by another holder — bridge skipped duplicate terminal replace (channel {})",
                                channel_id
                            );
                            // The holder owns delivery, so the inflight stays for its retry.
                            preserve_inflight_for_cleanup_retry = true;
                            bridge_skip_holder_owns_inflight = true;
                        } else {
                            // `Held(lease)` commits through the lease; `NoRange`
                            // delivers without a lease and without offset advance.
                            let lease = match lease_acquire {
                                BridgeLeaseAcquire::Held(lease) => Some(lease),
                                _ => None,
                            };
                            {
                                let replace = || {
                                    BodySource::inherited().observe(
                                        BodySite::BridgeTerminal,
                                        BodyOffer::Body,
                                        gateway.replace_message_with_outcome(
                                            channel_id,
                                            current_msg_id,
                                            &delivery_response,
                                        ),
                                    )
                                };
                                // `None` sent nothing (O owns the channel or its identity is
                                // held) and stays uncommitted like a failed replace.
                                let replace_outcome = census_source
                                    .clone()
                                    .scope(terminal_controller_cutover::sent_under(
                                        body_claim, replace,
                                    ))
                                    .await;
                                // A fallback that posted the whole response as a fresh message
                                // still delivered it, so recovery must not re-deliver this turn.
                                let fallback_delivered = matches!(
                                    &replace_outcome,
                                    Some(Ok(super::super::formatting::ReplaceLongMessageOutcome::SentFallbackAfterEditFailure { .. }))
                                );
                                let replace_committed = replace_outcome.is_some_and(|outcome| {
                                    turn_bridge_replace_outcome_committed(
                                        shared_owned.as_ref(),
                                        &provider,
                                        channel_id,
                                        current_msg_id,
                                        inflight_state.tmux_session_name.as_deref(),
                                        outcome,
                                        dispatch_id.as_deref(),
                                        adk_session_key.as_deref(),
                                        Some(turn_id.as_str()),
                                        "turn_bridge_terminal_replace",
                                    )
                                });
                                // confirmed_end advances only through the lease commit.
                                let outcome = if let Some(lease) = lease {
                                    let lease_range = lease.range();
                                    let outcome = if replace_committed {
                                        crate::services::discord::LeaseOutcome::Delivered
                                    } else {
                                        crate::services::discord::LeaseOutcome::NotDelivered
                                    };
                                    let committed = lease.commit_and_advance(
                                        shared_owned.as_ref(),
                                        watcher_owner_channel_id,
                                        inflight_state.tmux_session_name.as_deref(),
                                        outcome,
                                    );
                                    // #3630: mirror delivered frontier for post-restart no-inflight dedup.
                                    if replace_committed && committed {
                                        super::super::outbound::delivery_record::record_delivered_frontier_with_body(
                                            shared_owned.as_ref(),
                                            &provider,
                                            watcher_owner_channel_id,
                                            inflight_state.tmux_session_name.as_deref(),
                                            lease_range,
                                            current_msg_id.get(),
                                            channel_id.get(),
                                            &spoken_delivery_response,
                                            Some(inflight_state.user_msg_id), // #4564 explicit inbound id (delivery channel)
                                        );
                                    }
                                    replace_committed
                                } else {
                                    // NoRange: no new bytes, so no lease and no advance.
                                    if replace_committed || fallback_delivered {
                                        record_delivered_input(
                                            &provider,
                                            channel_id,
                                            &inflight_state,
                                        );
                                    }
                                    replace_committed
                                };
                                if outcome {
                                    terminal_delivery_committed = true;
                                    terminal_body_visible = true;
                                    if single_message_panel_footer_mode {
                                        completion_footer_terminal_text =
                                            Some(delivery_response.clone());
                                    }
                                } else {
                                    preserve_inflight_for_cleanup_retry = true;
                                    if fallback_delivered {
                                        // Recovery must not treat the fallback as undelivered.
                                        inflight_state.response_sent_offset = full_response.len();
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                let delivery_arguments =
                    super::headless_delivery::assemble_headless_delivery_arguments(
                        &inflight_state,
                        super::headless_delivery::HeadlessDeliveryInputs {
                            shared: &shared_owned,
                            channel_id,
                            owning_user_msg_id: user_msg_id,
                            session_key: adk_session_key.as_deref(),
                            // #5159: the identity this answer posts under is decided
                            // from the turn's provider, not from the delivery path.
                            provider: &provider,
                            content: &delivery_response,
                            cancel_token: Some(cancel_token.as_ref()),
                        },
                    );
                let delivery_outcome =
                    enqueue_claimed_headless_delivery(body_claim, delivery_arguments).await;
                if matches!(
                    delivery_outcome,
                    super::headless_delivery::HeadlessDeliveryOutcome::Delivered
                ) {
                    record_delivered_input(&provider, channel_id, &inflight_state);
                }
                match super::headless_delivery::headless_delivery_disposition(&delivery_outcome) {
                    super::headless_delivery::HeadlessDeliveryDisposition::Commit => {
                        crate::services::discord::outbound::body_census::BodySource::from_state(
                            &inflight_state,
                        )
                        .reason(crate::services::tui_o::channel_policy::ClaimReason::NoClaim)
                        .observe(
                            crate::services::tui_o::cutover::BodySite::BridgeHeadless,
                            crate::services::discord::outbound::body_census::BodyOffer::Unknown,
                            cleanup_headless_streaming_placeholder_after_delivery(
                                shared_owned.as_ref(),
                                channel_id,
                                current_msg_id,
                                status_panel_msg_id,
                                &last_edit_text,
                                &provider,
                            ),
                        )
                        .await;
                        terminal_delivery_committed = true;
                        terminal_body_visible = true;
                        if single_message_panel_footer_mode {
                            completion_footer_terminal_text = Some(delivery_response.clone());
                        }
                    }
                    super::headless_delivery::HeadlessDeliveryDisposition::PreserveForRetry {
                        surfaced_error,
                    } => {
                        super::headless_delivery::preserve_ambiguous_headless_delivery_for_retry(
                            &mut preserve_inflight_for_cleanup_retry,
                        );
                        let surfaced_error = surfaced_error.unwrap_or("no outbox row returned");
                        let ts = chrono::Local::now().format("%H:%M:%S");
                        tracing::warn!(
                            "  [{ts}] ⚠ headless delivery remained ambiguous for channel {}: {} — preserving inflight for retry (full_response not yet delivered)",
                            channel_id,
                            surfaced_error
                        );
                        // Symmetric with the can_deliver_directly failure arm: the answer was NOT confirmed delivered → do NOT let finalization clear inflight (it is the only persisted full_response). Preserving routes disposition through save_inflight_state so recovery can re-deliver.
                    }
                }
            }
        }

        epilogue_response = Some(delivery_response);
    }
    let mut input_marked = false;
    if let Some(delivery_response) = epilogue_response {
        handle_delivery_epilogue(
            DeliveryEpilogueMessage::PostCommit,
            DeliveryEpilogueContext {
                shared_owned: &shared_owned,
                gateway: &gateway,
                cancel_token: &cancel_token,
                provider: &provider,
                channel_id,
                user_msg_id,
                current_msg_id,
                adk_session_key: &adk_session_key,
                adk_cwd: &adk_cwd,
                dispatch_id: &dispatch_id,
                turn_id: &turn_id,
                full_response: &full_response,
                delivery_response: &delivery_response,
                cancelled,
                transport_error,
                provider_failure,
                recovery_retry,
                resume_failure_detected,
                busy_attempt_cost,
                claude_tui_followup_pre_submit_requeue_candidate,
                claude_tui_busy_requeue_pending,
                tui_error_classification,
                #[cfg(unix)]
                bridge_tui_gate_outcome_early,
                terminal_delivery_committed,
                already_receipted,
                terminal_body_visible,
                preserve_inflight_for_cleanup_retry,
                should_complete_work_dispatch_after_delivery,
                should_fail_dispatch_after_delivery,
                bridge_relay_delegated_to_watcher,
                watcher_delivery_pin: ctx.watcher_delivery_pin.as_ref(),
                inflight_generation,
                transcript_terminal_error: ctx.transcript_terminal_error,
            },
            DeliveryEpilogueState {
                input_marked: &mut input_marked,
                response_sent_offset: &mut response_sent_offset,
                inflight_state: &mut inflight_state,
                terminal_full_replay_cleanup_msg_ids: &mut terminal_full_replay_cleanup_msg_ids,
                bridge_should_emit_completion: &mut bridge_should_emit_completion,
                status_panel_terminal_committed: &mut status_panel_terminal_committed,
                busy_requeue_outcome: &mut busy_requeue_outcome,
            },
        )
        .await;
    }
    // O posts this answer; mark its input only if the epilogue left it unmarked.
    #[cfg(unix)]
    if let Some(user_msg_id) = user_msg_id
        && !input_marked
        && completion_proof::ran_to_end(
            &ctx,
            &inflight_state,
            preserve_inflight_for_cleanup_retry
                || auto_retry.queued()
                || busy_requeue_outcome.is_some()
                || claude_tui_busy_requeue_pending,
        )
    {
        let done = super::super::outbound::completed_turn_ledger::o_pending::mark_o_done;
        done(&shared_owned, &inflight_state, user_msg_id).await;
    }
    // A terminal answer without a busy requeue unties the card so no later turn edits it; any
    // spent retries stay with the input.
    if busy_requeue_outcome.is_none() && completion_proof::waiting(&inflight_state).is_none() {
        super::busy_followup_retry_store::release_notice(&provider, channel_id, &inflight_state);
    }
    TerminalOutcomeDeliveryOutput {
        outcome: terminal_outcome,
        shared_owned,
        gateway,
        provider,
        cancel_token,
        turn_id,
        user_text_owned,
        adk_session_key,
        adk_cwd,
        dispatch_id,
        new_session_id,
        new_raw_provider_session_id,
        full_response,
        provider_failure,
        active_background_child_session_ids,
        pending_long_running_open_after_state_save,
        pending_long_running_retarget_after_state_save,
        long_running_placeholder_active,
        inflight_state,
        api_friction_reports,
        status_panel_terminal_committed,
        bridge_should_emit_completion,
        completion_footer_terminal_text,
        busy_requeue_outcome,
        preserve_inflight_for_cleanup_retry,
        body_held_for_child_writer,
        bridge_skip_holder_owns_inflight,
        terminal_delivery_committed,
        resume_failure_detected,
        auto_retry,
        terminal_empty_response_notice,
        terminal_full_replay_cleanup_msg_ids,
        response_sent_offset,
        turn_start,
    }
}
