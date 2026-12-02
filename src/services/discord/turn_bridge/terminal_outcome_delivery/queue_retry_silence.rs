use super::*;
use crate::services::discord::turn_bridge::chunk_compose::body_mutation_telemetry::{
    BodyMutationCorrelation, BodyMutationSite, observe_body_mutation,
};

fn should_silence_requeued_response(
    retry_candidate: bool,
    claude_tui_followup_busy_readiness_timeout: bool,
    queue_status_card_enabled: bool,
) -> bool {
    retry_candidate && !claude_tui_followup_busy_readiness_timeout && !queue_status_card_enabled
}

pub(super) fn apply(
    retry_candidate: bool,
    claude_tui_followup_busy_readiness_timeout: bool,
    full_response: &mut String,
    inflight_state: &mut InflightTurnState,
) {
    if should_silence_requeued_response(
        retry_candidate,
        claude_tui_followup_busy_readiness_timeout,
        super::super::super::queue_reactions::queue_status_presentation::queue_status_card_enabled(
        ),
    ) {
        // Local and durable bodies are blanked together; without a record the readout
        // jumps from `after_len=N` to `before_len=0`, indistinguishable from loss.
        observe_body_mutation(
            BodyMutationSite::SilenceRequeuedResponse,
            BodyMutationCorrelation::from_inflight_row(inflight_state),
            full_response.as_str(),
            "",
        );
        full_response.clear();
        inflight_state.full_response.clear();
        inflight_state.silent_turn = true;
    }
}

#[cfg(test)]
mod tests {
    use super::should_silence_requeued_response;
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::turn_bridge::chunk_compose::body_mutation_telemetry::body_mutation_telemetry_tests::captured_logs;
    use crate::services::provider::ProviderKind;

    fn silenced_row() -> InflightTurnState {
        let mut row = InflightTurnState::new(
            ProviderKind::Codex,
            5_938_012,
            None,
            343_742_347_365_974_026,
            77_010,
            18,
            String::new(),
            None,
            None,
            None,
            None,
            0,
        );
        row.full_response = "COUNT-001\nCOUNT-002\n".to_string();
        row
    }

    #[test]
    fn busy_readiness_timeout_keeps_notice_deliverable() {
        assert!(!should_silence_requeued_response(true, true, false));
    }
}
