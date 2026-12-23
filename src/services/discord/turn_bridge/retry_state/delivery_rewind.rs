//! Delivery rewind persistence and local frontier reconciliation.

use super::*;
use crate::services::discord::inflight::StreamRelayAuthority;
use crate::utils::format::floor_char_boundary;

pub(in crate::services::discord::turn_bridge) fn sync_response_delivery_state(
    full_response: &str,
    response_sent_offset: &mut usize,
    inflight_state: &mut InflightTurnState,
) {
    *response_sent_offset = floor_char_boundary(full_response, *response_sent_offset);
    inflight_state.full_response = full_response.to_string();
    inflight_state.response_sent_offset = *response_sent_offset;
}

pub fn sync_terminal_error_delivery_state(
    full_response: &str,
    response_sent_offset: &mut usize,
    inflight_state: &mut InflightTurnState,
) {
    *response_sent_offset = 0;
    sync_response_delivery_state(full_response, response_sent_offset, inflight_state);
}

pub(in crate::services::discord::turn_bridge) fn bridge_confirmed_response_sent_offset_seed(
    owner: crate::services::discord::inflight::RelayOwnerKind,
    response_sent_offset: usize,
) -> usize {
    match owner {
        crate::services::discord::inflight::RelayOwnerKind::None => response_sent_offset,
        crate::services::discord::inflight::RelayOwnerKind::Watcher
        | crate::services::discord::inflight::RelayOwnerKind::StandbyRelay
        | crate::services::discord::inflight::RelayOwnerKind::SessionBoundRelay
        | crate::services::discord::inflight::RelayOwnerKind::Unknown => 0,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn refresh_delivery_rewind_state(inflight_state: &mut InflightTurnState) -> bool {
    let captured_nonce = inflight_state.turn_nonce.clone();
    refresh_owned_delivery_rewind_state(inflight_state, captured_nonce.as_deref())
}

/// Adopts the reloaded row only while it is still the episode `captured_nonce` names, so a
/// successor's row never replaces the local or receives this turn's settlement authority.
fn refresh_owned_delivery_rewind_state(
    inflight_state: &mut InflightTurnState,
    captured_nonce: Option<&str>,
) -> bool {
    let Some(provider) = inflight_state.provider_kind() else {
        return false;
    };
    let expected_identity =
        crate::services::discord::inflight::InflightTurnIdentity::from_state(inflight_state);
    let Some(mut reloaded) = crate::services::discord::inflight::load_inflight_state(
        &provider,
        inflight_state.channel_id,
    ) else {
        return false;
    };
    if !expected_identity.matches_state(&reloaded) || !reloaded.owned_by_turn_nonce(captured_nonce)
    {
        return false;
    }
    reloaded.preserve_intake_outbox_identity_from(inflight_state);
    *inflight_state = reloaded;
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryRewindPersistOutcome {
    Saved,
    Rejected,
    PersistError,
}

impl DeliveryRewindPersistOutcome {
    fn saved(self) -> bool {
        matches!(self, Self::Saved)
    }
}

fn persist_delivery_rewind(
    inflight_state: &mut InflightTurnState,
    captured_nonce: Option<&str>,
    expected_owner: StreamRelayAuthority,
    reason: crate::services::discord::inflight::InflightDeliveryRewindReason,
    channel_id: ChannelId,
) -> DeliveryRewindPersistOutcome {
    match crate::services::discord::inflight::save_inflight_delivery_rewind_if_matches_identity(
        inflight_state,
        captured_nonce,
        expected_owner,
        reason,
    ) {
        Ok(saved) => {
            if saved {
                refresh_owned_delivery_rewind_state(inflight_state, captured_nonce);
                DeliveryRewindPersistOutcome::Saved
            } else {
                DeliveryRewindPersistOutcome::Rejected
            }
        }
        Err(error) => {
            tracing::warn!(
                channel_id = channel_id.get(),
                reason = reason.as_str(),
                error = %error,
                "turn_bridge failed to persist legitimate delivery rewind; preserving local rewind state"
            );
            DeliveryRewindPersistOutcome::PersistError
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn persist_terminal_error_delivery_rewind(
    inflight_state: &mut InflightTurnState,
    expected_owner: StreamRelayAuthority,
    channel_id: ChannelId,
) -> DeliveryRewindPersistOutcome {
    let captured_nonce = inflight_state.turn_nonce.clone();
    persist_delivery_rewind(
        inflight_state,
        captured_nonce.as_deref(),
        expected_owner,
        crate::services::discord::inflight::InflightDeliveryRewindReason::TerminalErrorReset,
        channel_id,
    )
}

pub(in crate::services::discord::turn_bridge) fn sync_terminal_error_delivery_state_for_bridge_owner(
    full_response: &str,
    response_sent_offset: &mut usize,
    bridge_confirmed_response_sent_offset: &mut usize,
    inflight_state: &mut InflightTurnState,
    channel_id: ChannelId,
) -> bool {
    if inflight_state.effective_relay_owner_kind()
        == crate::services::discord::inflight::RelayOwnerKind::Unknown
    {
        return false;
    }
    let expected_owner = StreamRelayAuthority::from_state(inflight_state);
    // One nonce, read before the local is touched, gates the write and both reloads.
    let captured_nonce = inflight_state.turn_nonce.clone();
    sync_terminal_error_delivery_state(full_response, response_sent_offset, inflight_state);
    let persisted = persist_delivery_rewind(
        inflight_state,
        captured_nonce.as_deref(),
        expected_owner,
        crate::services::discord::inflight::InflightDeliveryRewindReason::TerminalErrorReset,
        channel_id,
    );
    if matches!(persisted, DeliveryRewindPersistOutcome::Rejected) {
        refresh_owned_delivery_rewind_state(inflight_state, captured_nonce.as_deref());
    }
    *response_sent_offset = inflight_state.response_sent_offset;
    *bridge_confirmed_response_sent_offset = *response_sent_offset;
    persisted.saved()
}
