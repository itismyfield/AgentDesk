//! Raw TUI error classification paired with provider error presentation.

use super::super::super::streaming_edit_text::{TuiErrorClassification, classify_raw_tui_error};
use super::provider_error_presentation::{ProviderErrorPresentation, provider_error_presentation};
use crate::services::provider::ProviderKind;
use chrono::{DateTime, Utc};

pub(super) fn resolve_tui_error(
    provider: &ProviderKind,
    message: &str,
    recorded_limit: Option<bool>,
    stderr: &str,
    fallback: impl FnOnce() -> Option<DateTime<Utc>>,
) -> (ProviderErrorPresentation, TuiErrorClassification) {
    (
        provider_error_presentation(
            provider.display_name(),
            message,
            stderr,
            recorded_limit,
            Utc::now(),
            fallback,
        ),
        // Classify the raw message before presentation folds `Error:` into a
        // spoiler. Finalization must not infer lifecycle behavior from UI text.
        classify_raw_tui_error(provider, message),
    )
}

#[cfg(test)]
mod tests {
    use super::{ProviderErrorPresentation, ProviderKind, TuiErrorClassification};
    fn resolve_tui_error(
        provider: &ProviderKind,
        message: &str,
        stderr: &str,
    ) -> (ProviderErrorPresentation, TuiErrorClassification) {
        super::resolve_tui_error(provider, message, None, stderr, || None)
    }
    use crate::services::agent_protocol::RuntimeHandoffKind;
    use crate::services::discord::turn_bridge::streaming_edit_text::{
        bridge_claude_tui_followup_busy_readiness_timeout,
        bridge_claude_tui_followup_requeue_prompt_error,
        claude_tui_followup_requeue_streaming_aware,
    };

    #[test]
    fn folded_readiness_timeout_from_error_arm_is_requeued_and_skips_quiescence() {
        let provider = ProviderKind::Claude;
        let (presentation, classification) = resolve_tui_error(
            &provider,
            concat!(
                "timeout waiting for claude tui follow-up prompt input readiness after 45s; ",
                "reason=prompt_marker_not_detected; previous_tui_turn_still_running=true; ",
                "prompt_marker_detected=false; ",
                "capture_available=true",
            ),
            "",
        );
        let ProviderErrorPresentation::Failure(full_response) = presentation else {
            panic!("readiness timeout must remain an ordinary provider failure");
        };

        // Exercise the actual Error-arm producer output: presentation is folded
        // and deliberately no longer starts with the legacy lifecycle marker.
        let folded_prefix = concat!("⚠️ provider가 응답을 완료하지 ", "못했어요.",);
        assert!(full_response.starts_with(folded_prefix));
        assert!(!full_response.trim_start().starts_with("Error:"));

        let requeue_candidate = bridge_claude_tui_followup_requeue_prompt_error(
            &provider,
            Some(RuntimeHandoffKind::ClaudeTui),
            &full_response,
            classification,
        );
        assert!(claude_tui_followup_requeue_streaming_aware(
            requeue_candidate,
            false,
        ));
        assert!(bridge_claude_tui_followup_busy_readiness_timeout(
            &provider,
            Some(RuntimeHandoffKind::ClaudeTui),
            classification,
        ));
        assert!(
            !bridge_claude_tui_followup_busy_readiness_timeout(
                &provider,
                Some(RuntimeHandoffKind::CodexTui),
                classification,
            ),
            "only a hosted Claude TUI follow-up may bypass the resume heuristic"
        );
        assert!(
            !bridge_claude_tui_followup_busy_readiness_timeout(
                &provider,
                Some(RuntimeHandoffKind::ClaudeTui),
                resolve_tui_error(
                    &provider,
                    "timeout waiting for claude tui follow-up prompt input readiness after 45s; reason=prompt_marker_not_detected; previous_tui_turn_still_running=false",
                    "",
                )
                .1,
            ),
            "a timeout without an active previous turn must not suppress native resume recovery"
        );
    }

    /// #4640 regression: a follow-up readiness timeout where the pane is idle at
    /// a ready prompt (prompt_marker_detected=true, hence
    /// previous_tui_turn_still_running=false) proves the resumed provider session
    /// is alive — only the follow-up input failed to confirm in time. It must be
    /// classified as a session-preserving readiness timeout so the empty-response
    /// no-handshake fallback does NOT kill the live tmux session for a fresh
    /// retry. Before #4640, only previous_tui_turn_still_running=true (marker
    /// absent) was preserved, so this restart follow-up case leaked to
    /// fresh-session and dropped the resumed session.
    #[test]
    fn readiness_timeout_idle_at_prompt_marker_preserves_live_session() {
        let provider = ProviderKind::Claude;
        let (presentation, classification) = resolve_tui_error(
            &provider,
            concat!(
                "timeout waiting for claude tui follow-up prompt input readiness after 45s; ",
                "reason=prompt_marker_unconfirmed; previous_tui_turn_still_running=false; ",
                "prompt_marker_detected=true; ",
                "capture_available=true",
            ),
            "",
        );
        assert!(
            bridge_claude_tui_followup_busy_readiness_timeout(
                &provider,
                Some(RuntimeHandoffKind::ClaudeTui),
                classification,
            ),
            "an idle-at-prompt readiness timeout (marker detected) proves the resumed \
             session is alive and must be preserved from the fresh-session fallback"
        );
        // The follow-up input never confirmed, so it is still requeued like any
        // other readiness timeout — preservation only blocks the destructive
        // fresh-session retry, it does not swallow the pending follow-up.
        let ProviderErrorPresentation::Failure(full_response) = presentation else {
            panic!("readiness timeout must remain an ordinary provider failure");
        };
        assert!(bridge_claude_tui_followup_requeue_prompt_error(
            &provider,
            Some(RuntimeHandoffKind::ClaudeTui),
            &full_response,
            classification,
        ));
    }
}
