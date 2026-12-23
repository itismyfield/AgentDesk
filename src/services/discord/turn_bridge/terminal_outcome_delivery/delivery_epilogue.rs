//! Post-commit terminal delivery epilogue for terminal outcome delivery.

use std::sync::Arc;

use super::*;

pub(super) enum DeliveryEpilogueMessage {
    PostCommit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeliveryEpilogueOutcome {
    Continue,
}

pub(super) use super::contracts::DeliveryEpilogueContext;

pub(super) struct DeliveryEpilogueState<'a> {
    pub(super) input_marked: &'a mut bool,
    pub(super) response_sent_offset: &'a mut usize,
    pub(super) inflight_state: &'a mut InflightTurnState,
    pub(super) terminal_full_replay_cleanup_msg_ids: &'a mut Vec<MessageId>,
    pub(super) bridge_should_emit_completion: &'a mut bool,
    pub(super) status_panel_terminal_committed: &'a mut bool,
    pub(super) busy_requeue_outcome: &'a mut Option<followup::FollowupRequeueOutcome>,
}

#[rustfmt::skip]
pub(super) async fn handle_delivery_epilogue(
    message: DeliveryEpilogueMessage,
    ctx: DeliveryEpilogueContext<'_>,
    state: DeliveryEpilogueState<'_>,
) -> DeliveryEpilogueOutcome {
    let (shared_owned, gateway) = (Arc::clone(ctx.shared_owned), Arc::clone(ctx.gateway));
    let (provider, channel_id) = (ctx.provider.clone(), ctx.channel_id);
    let (user_msg_id, current_msg_id) = (ctx.user_msg_id, ctx.current_msg_id);
    let adk_session_key = ctx.adk_session_key;
    let (dispatch_id, turn_id) = (ctx.dispatch_id, ctx.turn_id);
    let full_response = ctx.full_response.clone();
    let delivery_response = ctx.delivery_response.clone();
    let claude_tui_followup_pre_submit_requeue_candidate =
        ctx.claude_tui_followup_pre_submit_requeue_candidate;
    let claude_tui_busy_requeue_pending = ctx.claude_tui_busy_requeue_pending;
    let terminal_delivery_committed = ctx.terminal_delivery_committed;
    let terminal_body_visible = ctx.terminal_body_visible;
    let preserve_inflight_for_cleanup_retry = ctx.preserve_inflight_for_cleanup_retry;

    let can_deliver_directly = gateway.can_deliver_directly();
    let inflight_generation = ctx.inflight_generation;
    let waiting = ctx.claude_tui_followup_pre_submit_requeue_candidate
        || ctx.claude_tui_busy_requeue_pending
        || state.busy_requeue_outcome.is_some();
    let input_confirmed = !waiting && super::completion_proof::input_confirmed(&provider, state.inflight_state, &full_response);
    let projection_allowed = ctx.terminal_delivery_committed && (input_confirmed || (ctx.provider_failure && !waiting));

    let mut response_sent_offset = *state.response_sent_offset;
    let inflight_state = &mut *state.inflight_state;
    let terminal_full_replay_cleanup_msg_ids =
        &mut *state.terminal_full_replay_cleanup_msg_ids;
    let bridge_should_emit_completion = *state.bridge_should_emit_completion;
    let status_panel_terminal_committed;
    let busy_requeue_outcome = &mut *state.busy_requeue_outcome;

    match message {
        DeliveryEpilogueMessage::PostCommit => {
        if terminal_delivery_committed {
            response_sent_offset = full_response.len();
            inflight_state.response_sent_offset = response_sent_offset;
            inflight_state.terminal_delivery_committed = true;
            inflight_state.full_response = full_response.clone();
            let mirror_outcome =
                crate::services::discord::inflight::save_inflight_state_if_identity_unchanged(
                    &mut *inflight_state,
                    "turn_bridge::terminal_delivery_committed_mirror@5536",
                );
            crate::services::discord::inflight::terminal_delivery_evidence_loss::warn_for_bridge_terminal_mirror_outcome(
                mirror_outcome,
                crate::services::discord::inflight::terminal_delivery_evidence_loss::BridgeEvidenceLossContext {
                    provider: &provider,
                    channel_id,
                    current_msg_id,
                    response_sent_offset,
                },
            );
            for frozen_msg_id in terminal_full_replay_cleanup_msg_ids.drain(..).filter(|_| !ctx.already_receipted) {
                // #5413/#3607: current_msg_id is the terminal answer and is
                // already excluded here, so no terminal-anchor guard is
                // needed — every drained id is a non-terminal streamed prefix.
                if frozen_msg_id == current_msg_id {
                    continue;
                }
                let (replay_outcome, replay_detail) = match gateway
                    .delete_message(channel_id, frozen_msg_id)
                    .await
                {
                    Ok(()) => {
                        tracing::info!(
                            target: "agentdesk::codex_rollout_handoff",
                            provider = %provider.as_str(),
                            channel_id = channel_id.get(),
                            message_id = frozen_msg_id.get(),
                            "turn_bridge removed streamed rollover prefix after full terminal replay"
                        );
                        ("committed", None)
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: "agentdesk::codex_rollout_handoff",
                            provider = %provider.as_str(),
                            channel_id = channel_id.get(),
                            message_id = frozen_msg_id.get(),
                            error = %error,
                            "turn_bridge failed to remove streamed rollover prefix after full terminal replay"
                        );
                        ("failed", Some(error))
                    }
                };
                crate::services::observability::emit_relay_delete(
                    provider.as_str(),
                    channel_id.get(),
                    frozen_msg_id.get(),
                    adk_session_key.as_deref(),
                    Some(turn_id.as_str()),
                    "full_terminal_replay_prefix",
                    "delete_nonterminal",
                    replay_outcome,
                    replay_detail.as_deref(),
                );
            }
        }

        if !terminal_delivery_committed || preserve_inflight_for_cleanup_retry || !projection_allowed || waiting {
            followup::requeue_if_needed(
                busy_requeue_outcome,
                (claude_tui_followup_pre_submit_requeue_candidate, claude_tui_busy_requeue_pending),
                (&shared_owned, &provider, channel_id),
                &inflight_state,
                dispatch_id.as_deref(),
                adk_session_key.as_deref(),
                followup::BusyAttempt {
                    turn_id: turn_id.as_str(),
                    cost: ctx.busy_attempt_cost,
                },
            )
            .await;
        }

        if !ctx.already_receipted && can_deliver_directly
            && !waiting
            && terminal_delivery_committed
            && !preserve_inflight_for_cleanup_retry
            && !delivery_response.trim().is_empty()
            && let Some(user_msg_id) = user_msg_id
        {
            // A delivered provider failure notice marks the request failed, not done.
            if ctx.provider_failure {
                *state.input_marked = tv_fail(&shared_owned, channel_id, user_msg_id, inflight_generation, "fail").await;
            } else if input_confirmed {
                *state.input_marked = tv_done(&shared_owned, channel_id, user_msg_id, inflight_generation, "bridge_terminal_delivery").await;
            }
        }

        td_warn(
            terminal_delivery_committed,
            preserve_inflight_for_cleanup_retry,
            channel_id,
        );
        status_panel_terminal_committed = status_panel_completion_ready_after_terminal_body(
            terminal_delivery_committed,
            terminal_body_visible,
            preserve_inflight_for_cleanup_retry,
        ) && projection_allowed;
        if status_panel_terminal_committed {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] ▶ Response sent");
            if let Ok(mut last) = shared_owned.last_turn_at.lock() {
                *last = Some(chrono::Local::now().to_rfc3339());
            }
        }
        }
    }

    *state.response_sent_offset = response_sent_offset;
    *state.bridge_should_emit_completion = bridge_should_emit_completion && projection_allowed && !ctx.already_receipted;
    *state.status_panel_terminal_committed = status_panel_terminal_committed;

    DeliveryEpilogueOutcome::Continue
}
