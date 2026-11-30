//! Stub: every channel still votes.

use super::super::session_enrichment::{ExecutorWitness, SessionEnrichment};
use super::composite::{RelayVerdict, RelayVerdictReport};
use crate::services::discord::relay_health::RelayHealthSnapshot;
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

pub(in crate::services::discord::health) fn quiescent(
    session: &SessionEnrichment,
    mailbox: &ChannelMailboxSnapshot,
    executor: ExecutorWitness,
    relay_health: &RelayHealthSnapshot,
) -> bool {
    false
}

pub(in crate::services::discord) fn withdraws(verdict: &RelayVerdict, quiescent: bool) -> bool {
    false
}

pub(in crate::services::discord) fn report(
    verdict: &RelayVerdict,
    governs_health_polarity: bool,
    quiescent: bool,
) -> RelayVerdictReport {
    RelayVerdictReport::of(verdict, governs_health_polarity)
}
