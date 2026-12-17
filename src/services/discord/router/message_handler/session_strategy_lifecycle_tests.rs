use super::*;

// #3208 (A): when the prior turn is genuinely in-flight (authoritative JSONL
// Streaming/UserSubmitted), the follow-up classifier flags a busy diagnostic
// with `previous_tui_turn_still_running=true`. The intake layer routes this to
// the queue-defer path WITHOUT entering the 45s readiness poll (gated on
// `transcript_turn_state.is_busy()`), so no readiness-timeout error surfaces.
#[cfg(unix)]
#[test]
fn claude_busy_followup_defers_to_queue_without_readiness_poll() {
    for busy in [
        crate::services::tui_turn_state::TuiTurnState::Streaming,
        crate::services::tui_turn_state::TuiTurnState::UserSubmitted,
    ] {
        assert!(
            busy.is_busy(),
            "{busy:?} must be the gate that skips the 45s readiness poll"
        );
        let snapshot = HostedTuiPromptReadinessSnapshot::jsonl_authoritative(true);
        let diagnostic = classify_claude_tui_followup_submission(
            &snapshot,
            "attached",
            None,
            "missing",
            busy,
            "AgentDesk-claude-adk-cc",
        )
        .expect("busy turn must yield a defer diagnostic");
        assert!(
            diagnostic.previous_tui_turn_still_running,
            "genuine busy turn must mark previous_tui_turn_still_running"
        );
        assert_eq!(diagnostic.transcript_turn_state, busy);
    }
}

#[cfg(unix)]
#[path = "s1_entry_tests.rs"]
mod s1_entry_tests;
