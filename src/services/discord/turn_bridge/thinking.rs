//! Redacted thinking marker and transcript-event helpers for stream content arms.

use super::*;

pub(super) fn thinking_status_line() -> String {
    "💭 Thinking...".to_string()
}

pub(super) fn redacted_thinking_transcript_event(
    _summary: Option<String>,
) -> SessionTranscriptEvent {
    SessionTranscriptEvent {
        kind: SessionTranscriptEventKind::Thinking,
        tool_name: None,
        summary: None,
        content: String::new(),
        status: Some("info".to_string()),
        is_error: false,
    }
}

#[cfg(test)]
mod thinking_redaction_tests {
    use super::*;

    // U-6 Policy clause 1 + clause 4: the transcript event we record for a
    // Thinking stream message must carry no raw model reasoning. Both
    // `summary` and `content` must be empty regardless of the input the
    // model sent, and the kind must be `Thinking` (so consumers can apply
    // the neutral marker policy in clause 2).
    #[test]
    fn redacted_thinking_event_drops_summary_and_keeps_content_blank() {
        for summary in [
            Some("internal scratchpad reasoning that must not leak".to_string()),
            None,
        ] {
            let event = redacted_thinking_transcript_event(summary);
            assert_eq!(event.kind, SessionTranscriptEventKind::Thinking);
            assert!(event.tool_name.is_none());
            assert!(
                event.summary.is_none(),
                "summary leaked: {:?}",
                event.summary
            );
            assert!(
                event.content.is_empty(),
                "content leaked: {:?}",
                event.content
            );
            assert_eq!(event.status.as_deref(), Some("info"));
            assert!(!event.is_error);
        }
    }

    // U-6 Policy clause 2: the user-visible thinking marker is a single
    // neutral string with no model text, no timers, no token counts.
    // It must be a stable identifier that the relay can deduplicate on.
    #[test]
    fn thinking_status_line_is_neutral_single_marker() {
        for _ in 0..=10 {
            assert_eq!(thinking_status_line(), "💭 Thinking...");
        }
    }
}
