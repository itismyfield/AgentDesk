use std::sync::Arc;
use std::time::Instant;

use crate::domain::ids::ChannelId;

use super::{ActiveTurnKind, ChannelMailboxState};
use crate::domain::provider::ProviderKind;
use crate::services::provider::CancelToken;

const UNIDENTIFIED_RELEASE_PROVIDER: &str = "unidentified";

pub(super) fn release_active_turn_anchor(
    state: &mut ChannelMailboxState,
    channel_id: ChannelId,
    provider: Option<&ProviderKind>,
) -> Option<Arc<CancelToken>> {
    let (removed_token, _) = detach_active_turn_anchor(state);
    tracing::debug!(
        channel_id = channel_id.get(),
        provider_measured = provider.is_some(),
        provider = provider.map_or(UNIDENTIFIED_RELEASE_PROVIDER, ProviderKind::as_str),
        released_token = removed_token.is_some(),
        "active-turn anchor release ran without consulting progress evidence"
    );
    removed_token
}

pub(super) fn detach_active_turn_anchor(
    state: &mut ChannelMailboxState,
) -> (Option<Arc<CancelToken>>, Option<Instant>) {
    let removed_token = state.cancel_token.take();
    let held = state
        .turn_started_instant
        .filter(|_| removed_token.is_some());
    state.active_request_owner = None;
    state.active_user_message_id = None;
    state.active_absorbed_source_ids.clear();
    state.active_turn_nonce = None;
    state.active_turn_kind = ActiveTurnKind::default();
    state.recovery_started_at = None;
    state.turn_started_at = None;
    state.turn_started_instant = None;
    (removed_token, held)
}
