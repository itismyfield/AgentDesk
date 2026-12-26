use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{CancelActiveTurnResult, ChannelMailboxHandle, ChannelMailboxMsg, StopCancel};
use crate::services::provider::CancelToken;
use crate::services::provider::cancel_token_claude_interrupt::herdr_stop_settlement_available;

impl ChannelMailboxHandle {
    pub async fn admit_herdr_user_stop_if_current(
        &self,
        expected_token: Arc<CancelToken>,
        reason: String,
    ) -> CancelActiveTurnResult {
        self.cancel_turn(super::CancelTarget::HerdrStop(expected_token), reason)
            .await
    }

    pub async fn cancel_active_turn_if_current_unless_herdr(
        &self,
        expected_token: Arc<CancelToken>,
        reason: String,
    ) -> StopCancel {
        self.request(
            |reply| ChannelMailboxMsg::CancelActiveTurnIfCurrentUnlessHerdr {
                expected_token,
                reason,
                reply,
            },
        )
        .await
        .unwrap_or(StopCancel::NotCurrent)
    }
}

pub(super) fn herdr_user_stop_intent(
    token: Option<Arc<CancelToken>>,
    reason: &str,
) -> CancelActiveTurnResult {
    let herdr = token
        .filter(|_| herdr_stop_settlement_available())
        .and_then(|token| Some((token.herdr_interrupt_state()?, token)));
    let Some((intent, token)) = herdr else {
        return CancelActiveTurnResult {
            token: None,
            already_stopping: false,
        };
    };
    let already_stopping =
        token.cancelled.load(Ordering::Acquire) || intent.user_stop.swap(true, Ordering::AcqRel);
    if !already_stopping {
        tracing::info!(reason, "herdr user stop intent recorded");
    }
    CancelActiveTurnResult {
        token: Some(token),
        already_stopping,
    }
}
