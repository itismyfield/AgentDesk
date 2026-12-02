//! Explicit absent/current response-anchor state and guarded materialization.

use super::*;

/// Detached bridge loops require a non-zero serenity id even when the durable
/// owner explicitly cleared its placeholder. This synthetic id is an in-memory
/// `None`; it must never cross a durable or observability boundary.
pub fn detached_current_msg_id_from_durable(durable_id: u64) -> MessageId {
    crate::services::discord::inflight::optional_message_id(durable_id).unwrap_or_else(|| {
        MessageId::new(headless_delivery::SYNTHETIC_HEADLESS_RECOVERY_PLACEHOLDER_ID)
    })
}

pub(super) fn durable_current_msg_id_from_detached(detached_id: MessageId) -> u64 {
    if detached_id.get() == headless_delivery::SYNTHETIC_HEADLESS_RECOVERY_PLACEHOLDER_ID {
        0
    } else {
        detached_id.get()
    }
}

pub(super) fn optional_durable_current_msg_id_from_detached(detached_id: MessageId) -> Option<u64> {
    let durable_id = durable_current_msg_id_from_detached(detached_id);
    (durable_id != 0).then_some(durable_id)
}

/// A confirmed turn-mode turn that runs without a response anchor.
pub(super) fn turn_mode_anchorless(channel_id: ChannelId, current_msg_id: MessageId) -> bool {
    optional_durable_current_msg_id_from_detached(current_msg_id).is_none()
        && crate::services::tui_o::turn_mode::transcript_turns(channel_id.get())
}

/// A lifecycle notice of a turn with no response anchor, as a reply to the user's own message.
/// The reply's returned id is the notice's only delivery evidence; the turn keeps no anchor.
pub(super) async fn send_anchorless_notice(
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    row: &InflightTurnState,
    content: &str,
    event: &'static str,
) -> Option<MessageId> {
    let http = shared.serenity_http_or_token_fallback()?;
    let user_msg_id = crate::services::discord::inflight::opt_message_id(row.user_msg_id)?;
    let nonce = row.turn_nonce.as_deref().unwrap_or_default();
    crate::services::discord::outbound::serenity_reference::send_referenced_lifecycle_notice(
        http,
        shared.clone(),
        channel_id,
        user_msg_id,
        content,
        format!("{event}:{nonce}"),
        event.to_string(),
    )
    .await
    .ok()
    .flatten()
}

pub(super) fn unbound_current_message_candidate(
    current_msg_id: MessageId,
    expected_durable_id: u64,
) -> Option<MessageId> {
    (!is_synthetic_headless_message_id(current_msg_id)
        && current_msg_id.get() != expected_durable_id)
        .then_some(current_msg_id)
}

pub(super) async fn cleanup_unbound_bridge_anchor<G: TurnGateway + ?Sized>(
    gateway: &G,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: ChannelId,
    message_id: MessageId,
) {
    let delete_failed = gateway
        .delete_message(channel_id, message_id)
        .await
        .is_err();
    if delete_failed {
        crate::services::discord::status_panel_orphan_store::enqueue(
            provider,
            token_hash,
            channel_id.get(),
            message_id.get(),
        );
    }
}

/// Sends an absent response anchor, then adopts it only after a guarded durable
/// 0 -> real bind. Any authority or current-message epoch advance during the
/// send aborts this bridge lease; every unbound candidate is deleted or queued
/// for orphan cleanup.
pub(super) async fn ensure_bridge_current_message_anchor<G: TurnGateway + ?Sized>(
    gateway: &G,
    provider: &ProviderKind,
    token_hash: &str,
    channel_id: ChannelId,
    expected_identity: &crate::services::discord::inflight::InflightTurnIdentity,
    captured_nonce: Option<&str>,
    current_msg_id: &mut MessageId,
    bridge_created_response_placeholder_msg_id: &mut Option<MessageId>,
    inflight_state: &mut InflightTurnState,
    anchor_text: &str,
) -> bool {
    if durable_current_msg_id_from_detached(*current_msg_id) != 0 {
        return true;
    }
    if !inflight_state.owned_by_turn_nonce(captured_nonce) {
        return false;
    }
    let expected_current_message = (
        inflight_state.current_msg_id,
        inflight_state.current_msg_len,
    );
    if expected_current_message.0 != 0 {
        return false;
    }
    let expected_relay_authority =
        crate::services::discord::inflight::StreamRelayAuthority::from_state(inflight_state);
    if !expected_relay_authority.bridge_owns_relay() {
        return false;
    }

    if let Some(stale_candidate) = bridge_created_response_placeholder_msg_id.take() {
        cleanup_unbound_bridge_anchor(gateway, provider, token_hash, channel_id, stale_candidate)
            .await;
    }
    let candidate = match TurnGateway::send_message(gateway, channel_id, anchor_text).await {
        Ok(candidate) => candidate,
        Err(error) => {
            tracing::warn!(
                channel_id = channel_id.get(),
                error = %error,
                "bridge could not recreate a cleared response placeholder"
            );
            return false;
        }
    };
    let expected_turn_start_offset = inflight_state.turn_start_offset;
    let bind = crate::services::discord::inflight::bind_recovery_anchor_if_matches_identity(
        provider,
        channel_id.get(),
        (
            expected_identity,
            expected_turn_start_offset,
            captured_nonce,
        ),
        expected_current_message.0,
        Some(expected_current_message.1),
        candidate.get(),
        anchor_text.len(),
        Some(expected_relay_authority),
        Some(inflight_state),
    );
    if bind == crate::services::discord::inflight::GuardedSaveOutcome::Saved {
        *current_msg_id = candidate;
        *bridge_created_response_placeholder_msg_id = Some(candidate);
        inflight_state.current_msg_id = candidate.get();
        inflight_state.current_msg_len = anchor_text.len();
        return true;
    }

    cleanup_unbound_bridge_anchor(gateway, provider, token_hash, channel_id, candidate).await;
    let Some((bound_id, bound_len)) =
        crate::services::discord::inflight::recovery_anchor_message_if_matches_identity(
            provider,
            channel_id.get(),
            (
                expected_identity,
                expected_turn_start_offset,
                captured_nonce,
            ),
            Some(expected_current_message),
            Some(expected_relay_authority),
            Some(inflight_state),
        )
    else {
        return false;
    };
    *current_msg_id = MessageId::new(bound_id);
    inflight_state.current_msg_id = bound_id;
    inflight_state.current_msg_len = bound_len;
    true
}

pub(super) async fn edit_bound_current_message<G: TurnGateway + ?Sized>(
    gateway: &G,
    channel_id: ChannelId,
    current_msg_id: MessageId,
    inflight_state: &mut InflightTurnState,
    content: &str,
) -> bool {
    let durable_id = durable_current_msg_id_from_detached(current_msg_id);
    if durable_id == 0 {
        return false;
    }
    let _ = TurnGateway::edit_message(gateway, channel_id, current_msg_id, content).await;
    inflight_state.current_msg_id = durable_id;
    inflight_state.current_msg_len = content.len();
    true
}
