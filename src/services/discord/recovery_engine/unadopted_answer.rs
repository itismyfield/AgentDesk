//! W31: an unpinned answer on a confirmed Claude/Codex TUI row O has not adopted is never sent or
//! receipted by recovery; the caller's mode says how its row ends.

use super::completion_delivery::{CapturedRecoveryDelivery, RECOVERY_NEUTRAL_NOTICE, carries_body};
use super::*;

/// What the hold does with that answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnadoptedAnswer {
    /// Restart settlement: the bodyless neutral notice ends the row.
    NeutralNotice,
    /// Replay debt: nothing is sent and the row keeps its cursor.
    Keep,
    /// Not an answer (the admitted stop notice): the captured relay sends it, anchor included.
    NotAnswer,
}

impl UnadoptedAnswer {
    /// The delivery that ends a held answer; `None` lets the captured relay go on.
    pub(super) async fn hold(
        self,
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        state: &inflight::InflightTurnState,
        text: &str,
    ) -> Option<CapturedRecoveryDelivery> {
        if self == Self::NotAnswer
            || state.requires_pinned_terminal_recovery()
            || !confirmed_tui_answer(state, text)
        {
            return None;
        }
        let outcome = match self {
            #[cfg(unix)]
            Self::NeutralNotice => {
                let neutral = RECOVERY_NEUTRAL_NOTICE;
                super::herdr_row_end::relay_neutral_notice(http, shared, state, neutral).await
            }
            _ => {
                let _ = (http, shared, RECOVERY_NEUTRAL_NOTICE);
                RecoveryRelayOutcome::TransientFailure
            }
        };
        let mut delivery = CapturedRecoveryDelivery::from(outcome);
        delivery.body_withheld = true;
        Some(delivery)
    }
}

/// A recovered answer on the row's own confirmed Claude/Codex TUI channel.
fn confirmed_tui_answer(state: &inflight::InflightTurnState, text: &str) -> bool {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    carries_body(state, text)
        && matches!(
            state.own_channel_kind(state.channel_id),
            Some(ClaudeTui | CodexTui)
        )
}
