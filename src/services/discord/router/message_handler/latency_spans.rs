use std::time::Instant;

#[derive(Debug, Clone, Copy)]
pub(super) struct IntakeLatencySpans {
    accepted_at: Instant,
    prep_done_at: Option<Instant>,
    input_written_at: Option<Instant>,
}

impl IntakeLatencySpans {
    #[must_use]
    pub(super) fn turn_claimed() -> Self {
        crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Claim);
        Self {
            accepted_at: Instant::now(),
            prep_done_at: None,
            input_written_at: None,
        }
    }

    pub(super) fn mark_prep_done(&mut self) {
        crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Prep);
        self.prep_done_at = Some(Instant::now());
    }

    pub(super) fn mark_input_written(&mut self) {
        crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Handoff);
        self.input_written_at = Some(Instant::now());
    }

    pub(super) fn log(&self, channel_id: u64, provider_label: &str, outcome: &str) {
        let ms = |start: Option<Instant>, end: Option<Instant>| {
            u64::try_from(end?.saturating_duration_since(start?).as_millis()).ok()
        };
        let accept_to_prep = ms(Some(self.accepted_at), self.prep_done_at);
        let prep_to_input = ms(self.prep_done_at, self.input_written_at);
        let accept_to_input = ms(Some(self.accepted_at), self.input_written_at);
        let text = |value: Option<u64>| value.map_or_else(|| "-".to_string(), |ms| ms.to_string());
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] [latency] channel={channel_id} provider={provider_label} outcome={outcome} accept→prep={}ms →input={}ms total={}ms",
            text(accept_to_prep),
            text(prep_to_input),
            text(accept_to_input),
        );
        crate::services::observability::emit_intake_latency_spans(
            provider_label,
            channel_id,
            outcome,
            prep_to_input,
            accept_to_input,
        );
    }
}
