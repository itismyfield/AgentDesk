use std::sync::atomic::Ordering;

use poise::serenity_prelude::MessageId;

use super::ChannelMailboxState;
use crate::services::provider::CancelToken;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryKickoffResult {
    Activated,
    AlreadyActiveSameEpisode,
    OccupiedDifferentEpisode,
    OccupiedCancelled,
    RefusedClosed,
    Unavailable,
}

impl RecoveryKickoffResult {
    pub fn activated_turn(self) -> bool {
        self == Self::Activated
    }
}

pub(super) fn kickoff_refusal(
    state: &ChannelMailboxState,
    candidate: &CancelToken,
    user_message_id: Option<MessageId>,
) -> Option<RecoveryKickoffResult> {
    if user_message_id.is_some_and(|id| state.remint_fence.refuses_discarded(&[id])) {
        return Some(RecoveryKickoffResult::Unavailable);
    }
    let occupant = state.cancel_token.as_deref()?;
    Some(occupied_kickoff_outcome(
        state,
        occupant,
        candidate,
        user_message_id,
    ))
}

fn occupied_kickoff_outcome(
    state: &ChannelMailboxState,
    occupant: &CancelToken,
    candidate: &CancelToken,
    user_message_id: Option<MessageId>,
) -> RecoveryKickoffResult {
    if occupant.cancelled.load(Ordering::Relaxed) {
        return RecoveryKickoffResult::OccupiedCancelled;
    }
    let same_nonce = candidate
        .turn_nonce()
        .is_some_and(|nonce| state.active_turn_nonce.as_deref() == Some(nonce));
    if same_nonce && state.active_user_message_id == user_message_id {
        RecoveryKickoffResult::AlreadyActiveSameEpisode
    } else {
        RecoveryKickoffResult::OccupiedDifferentEpisode
    }
}
