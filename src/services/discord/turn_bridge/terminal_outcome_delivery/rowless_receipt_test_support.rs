use super::super::{capture_bridge_clear_fence, completion_postlude as postlude, guards};
use super::delivery_epilogue_test_support::{
    DRIVER_CHANNEL_ID, DRIVER_CURRENT_MSG_ID, DRIVER_TIMEOUT, TerminalDeliveryDriver,
};
use super::{
    BridgeOutputOwner, TerminalOutcomeDeliveryContext, TerminalOutcomeDeliveryOutput,
    TerminalOutcomeDeliveryState, run_terminal_outcome_delivery,
};
use crate::services::discord::inflight::TurnSource;
use poise::serenity_prelude::{ChannelId, MessageId};

pub async fn run(
    ctx: TerminalOutcomeDeliveryContext,
    state: TerminalOutcomeDeliveryState,
) -> TerminalOutcomeDeliveryOutput {
    tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("rowless terminal must finish without a retry spin")
}

// Pass the terminal driver's output to the production postlude.
pub async fn run_postlude(
    driver: &TerminalDeliveryDriver,
    output: TerminalOutcomeDeliveryOutput,
    footer: bool,
    cancelled: bool,
) {
    run_postlude_for_owner(driver, output, footer, cancelled, None).await;
}

pub async fn run_postlude_for_owner(
    driver: &TerminalDeliveryDriver,
    output: TerminalOutcomeDeliveryOutput,
    footer: bool,
    cancelled: bool,
    owner: Option<BridgeOutputOwner>,
) {
    let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    let (_, rx) = std::sync::mpsc::channel();
    let fence = tokio::sync::OnceCell::new();
    let _ = capture_bridge_clear_fence(&driver.shared, channel_id, rx, &fence).await;
    let user_id = output.inflight_state.user_msg_id;
    let is_external_input_tui_direct =
        output.inflight_state.turn_source == TurnSource::ExternalInput;
    let mut completion_guard =
        guards::CompletionGuard::for_completion_test(driver.shared.clone(), channel_id, user_id);
    output.handoff_completion_authority(&mut completion_guard);
    let inflight_guard = guards::InflightCleanupGuard::for_completion_test(
        &output.inflight_state,
        driver.shared.token_hash.clone(),
    );
    let ctx = postlude::CompletionPostludeContext {
        shared_owned: output.shared_owned,
        gateway: output.gateway,
        channel_id,
        provider: output.provider,
        cancel_token: output.cancel_token,
        user_msg_id: (user_id != 0).then(|| MessageId::new(user_id)),
        turn_id: output.turn_id,
        request_owner_name: String::new(),
        final_session_status: "idle",
        status_panel_started_at: 0,
        has_queued_turns: false,
        defer_watcher_resume: true,
        can_chain_locally: true,
        single_message_panel_footer_mode: footer,
        is_external_input_tui_direct,
        context_window_tokens: 0,
        context_compact_percent: 0,
        clear_fence: fence.into_inner().unwrap(),
        turn_start: output.turn_start,
    };
    let state = postlude::CompletionPostludeState {
        watcher_delivery_pin: driver.parts().0.watcher_delivery_pin,
        full_response: output.full_response,
        user_text_owned: output.user_text_owned,
        role_binding: None,
        adk_session_key: None,
        adk_session_name: None,
        adk_session_info: None,
        adk_cwd: None,
        dispatch_id: None,
        dispatch_kind: None,
        new_session_id: None,
        new_raw_provider_session_id: None,
        status_panel_terminal_committed: output.status_panel_terminal_committed,
        bridge_should_emit_completion: output.bridge_should_emit_completion,
        current_msg_id: MessageId::new(DRIVER_CURRENT_MSG_ID),
        status_panel_msg_id: Some(MessageId::new(
            output
                .inflight_state
                .status_message_id
                .unwrap_or(DRIVER_CURRENT_MSG_ID),
        )),
        last_status_panel_text: "working".into(),
        completion_footer_terminal_text: output.completion_footer_terminal_text,
        busy_requeue_outcome: output.busy_requeue_outcome,
        spin_idx: 0,
        status_panel_generation: 0,
        preserve_inflight_for_cleanup_retry: output.preserve_inflight_for_cleanup_retry,
        body_held_for_child_writer: output.body_held_for_child_writer,
        tmux_last_offset: Some(64),
        watcher_owner_channel_id: channel_id,
        bridge_relay_delegated_to_watcher: owner.is_some(),
        is_prompt_too_long: false,
        resume_failure_detected: false,
        auto_retry: output.auto_retry,
        recovery_retry: false,
        rx_disconnected: false,
        tmux_handed_off: false,
        bridge_output_owner: owner,
        terminal_delivery_committed: output.terminal_delivery_committed,
        legacy_body_retired: output.legacy_body_retired,
        terminal_session_reset_required: false,
        transcript_events: Vec::new(),
        accumulated_input_tokens: 0,
        accumulated_cache_create_tokens: 0,
        accumulated_cache_read_tokens: 0,
        accumulated_output_tokens: 0,
        accumulated_memory_input_tokens: 0,
        accumulated_memory_output_tokens: 0,
        input_not_submitted: false,
        transport_error: output.provider_failure,
        provider_failure: output.provider_failure,
        api_friction_reports: Vec::new(),
        cancelled,
        restart_followup_pending: None,
        bridge_skip_holder_owns_inflight: output.bridge_skip_holder_owns_inflight,
        completion_guard,
        inflight_guard,
        inflight_state: output.inflight_state,
    };
    tokio::time::timeout(
        DRIVER_TIMEOUT,
        postlude::run_completion_postlude(ctx, state),
    )
    .await
    .unwrap();
}
