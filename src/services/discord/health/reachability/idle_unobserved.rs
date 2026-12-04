//! Which never-observed channel gives up its health vote: one with no input, no turn and nothing
//! attached has no relay to observe. Its verdict stays `Unknown` and still permits no health.

use super::super::session_enrichment::{ExecutorWitness, SessionEnrichment};
use super::composite::{RelayVerdict, RelayVerdictReport, RelayVerdictTier};
use super::verdict::ReachabilityUnknownReason;
use crate::services::discord::relay_health::{RelayActiveTurn, RelayHealthSnapshot};
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

/// Nothing to relay here. Input counts past the waiting depth: one being delivered or reserved for
/// a claim is still owed, and an unwitnessed executor or an unread row is not an absent one.
pub(in crate::services::discord::health) fn quiescent(
    session: &SessionEnrichment,
    mailbox: &ChannelMailboxSnapshot,
    executor: ExecutorWitness,
    relay_health: &RelayHealthSnapshot,
) -> bool {
    if !(session.inflight_absence_confirmed && session.owned_executors_absent) {
        return false;
    }
    let no_turn = matches!(relay_health.active_turn, RelayActiveTurn::None);
    let no_row = !session.inflight_state_present;
    let no_executor = !session.watcher_attached && matches!(executor, ExecutorWitness::Absent);
    mailbox_idle(mailbox) && no_turn && no_row && no_executor
}

/// The mailbox's half: no input owed and no turn held.
pub(in crate::services::discord::health) fn mailbox_idle(mailbox: &ChannelMailboxSnapshot) -> bool {
    !mailbox.holds_input()
        && mailbox.pending_user_dispatch.is_none()
        && mailbox.cancel_token.is_none()
        && mailbox.active_request_owner.is_none()
        && mailbox.recovery_started_at.is_none()
}

/// Only a never-observed verdict Tier A decided; a worse external claim still degrades.
pub(in crate::services::discord) fn withdraws(verdict: &RelayVerdict, quiescent: bool) -> bool {
    quiescent
        && matches!(verdict.decided_by(), RelayVerdictTier::InBand)
        && verdict.in_band().unknown_reason() == Some(ReachabilityUnknownReason::NeverObserved)
}

/// The published verdict, naming this withdrawal as the abstention it is.
pub(in crate::services::discord) fn report(
    verdict: &RelayVerdict,
    governs_health_polarity: bool,
    quiescent: bool,
) -> RelayVerdictReport {
    let mut report = RelayVerdictReport::of(verdict, governs_health_polarity);
    report.health_polarity_abstained |= withdraws(verdict, quiescent);
    report
}
