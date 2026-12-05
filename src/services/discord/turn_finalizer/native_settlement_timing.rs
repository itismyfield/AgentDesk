//! Process-local observations for a live Claude primary input's settlement.
use std::time::Instant;

#[derive(Default)]
pub(super) struct Timing {
    pub(super) membership: Option<Instant>,
    pub(super) closed: Option<Instant>,
    pub(super) evidence_ready: Option<Instant>,
    pub(super) first_offer: Option<Instant>,
    pub(super) result_saved: Option<Instant>,
    pub(super) mailbox_released: Option<Instant>,
    pub(super) inflight_cas: Option<(Instant, bool, &'static str)>,
    pub(super) first_cas_failure: Option<(Instant, &'static str)>,
}

impl Timing {
    pub(super) fn finish(&self, channel_id: u64, turn_id: u64, queue_eligible: Option<Instant>) {
        let Some(start) = [
            self.membership,
            self.closed,
            self.evidence_ready,
            self.first_offer,
        ]
        .into_iter()
        .flatten()
        .min() else {
            return;
        };
        let ms = |at: Option<Instant>| {
            at.map(|at| at.saturating_duration_since(start).as_millis() as u64)
        };
        tracing::info!(
            event = "claude_native_settlement_timing",
            channel_id,
            turn_id,
            membership_ms = ?ms(self.membership),
            closed_ms = ?ms(self.closed),
            evidence_ready_ms = ?ms(self.evidence_ready),
            first_executed_offer_ms = ?ms(self.first_offer),
            result_saved_ms = ?ms(self.result_saved),
            mailbox_released_ms = ?ms(self.mailbox_released),
            inflight_cas_ms = ?ms(self.inflight_cas.map(|(at, _, _)| at)),
            inflight_cas_succeeded = ?self.inflight_cas.map(|(_, succeeded, _)| succeeded),
            inflight_cas_reason = ?self.inflight_cas.map(|(_, _, reason)| reason),
            first_inflight_cas_failure_ms = ?ms(self.first_cas_failure.map(|(at, _)| at)),
            first_inflight_cas_failure_reason = ?self.first_cas_failure.map(|(_, reason)| reason),
            queue_eligible_ms = ?ms(queue_eligible),
            total_ms = ?ms(Some(Instant::now())),
            "Claude native settlement timing"
        );
    }
}
