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

    fn accept_to_prep_ms(&self) -> Option<u128> {
        self.prep_done_at
            .map(|end| end.saturating_duration_since(self.accepted_at).as_millis())
    }

    fn prep_to_input_ms(&self) -> Option<u128> {
        match (self.prep_done_at, self.input_written_at) {
            (Some(start), Some(end)) => Some(end.saturating_duration_since(start).as_millis()),
            _ => None,
        }
    }

    fn accept_to_input_ms(&self) -> Option<u128> {
        self.input_written_at
            .map(|end| end.saturating_duration_since(self.accepted_at).as_millis())
    }

    pub(super) fn log(&self, channel_id: u64, provider_label: &str, outcome: &str) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] [latency] channel={channel_id} provider={provider_label} outcome={outcome} {}",
            format_spans(
                self.accept_to_prep_ms(),
                self.prep_to_input_ms(),
                self.accept_to_input_ms(),
            )
        );
        crate::services::observability::emit_intake_latency_spans(
            provider_label,
            channel_id,
            outcome,
            self.prep_to_input_ms().map(saturating_u64),
            self.accept_to_input_ms().map(saturating_u64),
        );
    }
}

fn saturating_u64(value: u128) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn format_spans(
    accept_to_prep_ms: Option<u128>,
    prep_to_input_ms: Option<u128>,
    accept_to_input_ms: Option<u128>,
) -> String {
    fn ms(value: Option<u128>) -> String {
        value.map_or_else(|| "-".to_string(), |value| value.to_string())
    }
    format!(
        "accept→prep={}ms →input={}ms total={}ms",
        ms(accept_to_prep_ms),
        ms(prep_to_input_ms),
        ms(accept_to_input_ms),
    )
}
