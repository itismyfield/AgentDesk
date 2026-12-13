use super::*;
use crate::services::discord::inflight::TurnSource;

pub(super) struct Route {
    pub(super) notice: Option<String>,
    pub(super) already_receipted: bool,
    pub(super) may_publish: bool,
    pub(super) preserve_inflight_for_cleanup_retry: bool,
    pub(super) terminal_outcome: TerminalOutcomeDeliveryOutcome,
}

pub(super) async fn prepare(
    ctx: &TerminalOutcomeDeliveryContext,
    state: &mut TerminalOutcomeDeliveryState,
    busy: bool,
) -> Route {
    if let Some((confirmed, guidance)) = admitted(ctx, state).await {
        return Route {
            notice: Some(guidance),
            already_receipted: false,
            may_publish: false,
            preserve_inflight_for_cleanup_retry: !confirmed,
            terminal_outcome: TerminalOutcomeDeliveryOutcome::Completed,
        };
    }
    if !ctx.cancelled && !ctx.transport_error && !ctx.is_prompt_too_long && !ctx.recovery_retry {
        completion_proof::capture((&state.provider, &state.inflight_state, &state.full_response))
            .await;
    }
    let (disposition, preserve_inflight_for_cleanup_retry, terminal_outcome) =
        foreign_terminal_handoff::prepare_receipt_disposition(ctx, state, busy).await;
    Route {
        notice: None,
        already_receipted: disposition
            == rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered,
        may_publish: disposition == rowless_receipt::TerminalReceiptDisposition::Continue,
        preserve_inflight_for_cleanup_retry,
        terminal_outcome,
    }
}

async fn admitted(
    ctx: &TerminalOutcomeDeliveryContext,
    state: &mut TerminalOutcomeDeliveryState,
) -> Option<(bool, String)> {
    if ctx.cancelled
        || ctx.is_prompt_too_long
        || ctx.recovery_retry
        || state.resume_failure_detected
        || ctx.tui_error_classification.input_not_submitted()
    {
        return None;
    }
    let row = &mut state.inflight_state;
    let notice = row.native_terminal_notice()?;
    let shared = &state.shared_owned;
    let Ok(actor) = shared.mailbox(ctx.channel_id).cancel_token().await else {
        return Some((false, notice.0));
    };
    let token = &state.cancel_token;
    let authorized = match &actor {
        Some(current) => {
            Arc::ptr_eq(current, token)
                && !crate::services::provider::cancel_requested(Some(current))
        }
        None => row.turn_source != TurnSource::ExternalInput && token.is_completion_cleanup(),
    };
    let committed = authorized
        && state.provider == ProviderKind::Codex
        && ctx.channel_id.get() == row.channel_id
        && token.turn_nonce() == row.turn_nonce.as_deref()
        && notice
            .deliver(
                shared.serenity_http_or_token_fallback().as_ref(),
                shared,
                row,
                actor,
            )
            .await;
    Some((committed, notice.0))
}

pub(super) fn classify(
    ctx: &TerminalOutcomeDeliveryContext,
    row: &InflightTurnState,
    resume_failure: bool,
    requeue: bool,
    empty_notice: bool,
    owned: bool,
    (full_response, delivery_response): (&str, &mut String),
) -> (bool, bool) {
    let failed = status_panel::provider_failure::is_provider_failure_turn(
        ctx.transport_error,
        resume_failure,
        requeue || ctx.claude_tui_followup_pre_submit_requeue_candidate,
        row.silent_turn,
        full_response,
    );
    let notice = (failed || empty_notice) && owned;
    if notice && failed {
        *delivery_response = full_response.to_owned();
    }
    (failed, notice)
}

pub(super) async fn send_anchorless(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    row: &InflightTurnState,
    response: &str,
) -> bool {
    current_message_anchor::send_anchorless_notice(
        shared,
        channel,
        row,
        response,
        "turn_bridge_o_notice",
    )
    .await
    .is_some()
}
