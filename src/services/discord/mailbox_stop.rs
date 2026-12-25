//! Raw mailbox cancel used by session restart.

use super::*;

pub async fn mailbox_cancel_active_turn(
    shared: &SharedData,
    channel_id: ChannelId,
) -> CancelActiveTurnResult {
    // Session restart keeps its existing raw cancellation and reset contract.
    let reason = "mailbox_cancel_active_turn";
    shared
        .mailbox(channel_id)
        .cancel_active_turn_with_reason(reason.into())
        .await
}
