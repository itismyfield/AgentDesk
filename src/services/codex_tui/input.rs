use super::host_input;
pub use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
use crate::services::tui_input::literal_chunks::split_literal_chunks;
const DEFAULT_LITERAL_CHUNK_CHARS: usize = 1800;

#[cfg(unix)]
pub mod compact;
pub(crate) mod composer_content;
mod composer_lock;
pub mod submission;
pub use submission::{
    owned_prompt_plan, prompt_submission_fits_pane, submission_readiness_from_ansi_pane,
};
mod composer_status;
mod herdr_cancel;
pub(crate) mod modal;
use composer_content::Composer;
pub use composer_content::{
    BoxedComposerEvidence, boxed_composer_evidence, submission_busy_in_pane,
    submission_modal_in_pane,
};
#[allow(unused_imports)]
pub use composer_lock::try_with_composer_mutation_lock;
pub(crate) use composer_lock::with_composer_mutation_lock;
pub use herdr_cancel::herdr_turn_in_progress;
pub(crate) use modal::pane_shows_codex_interactive_modal;

const PROMPT_READY_DEBUG_TAIL_LINES: usize = 24;
const PROMPT_READY_DEBUG_TAIL_BYTES: usize = 4096;
pub const PROMPT_READY_CANCELLED_ERROR: &str = "codex tui prompt readiness wait cancelled";

pub fn is_prompt_ready_timeout_error(error: &str) -> bool {
    error.starts_with("timeout waiting for codex tui")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptReadinessSnapshot {
    pub composer_marker_detected: bool,
    pub tmux_pane_alive: bool,
    pub capture_available: bool,
    pub pane_tail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TuiInputAction {
    Literal(String),
    PasteBuffer(String),
    Enter,
    Escape,
}

/// Plan the sequence of tmux input actions required to deliver `prompt`
/// to a Codex TUI composer. Multiline prompts use a paste buffer so
/// embedded newlines do not get interpreted as `Enter` submissions.
pub fn plan_prompt_submit(prompt: &str) -> Result<Vec<TuiInputAction>, String> {
    validate_prompt_text(prompt)?;
    validate_prompt_not_empty(prompt)?;
    let mut actions = if prompt.contains(['\n', '\r']) {
        vec![TuiInputAction::PasteBuffer(prompt.to_string())]
    } else {
        split_literal_chunks(prompt, DEFAULT_LITERAL_CHUNK_CHARS)
            .into_iter()
            .map(TuiInputAction::Literal)
            .collect::<Vec<_>>()
    };
    actions.push(TuiInputAction::Enter);
    Ok(actions)
}

#[derive(Debug)]
pub enum CodexFollowupPromptSubmitOutcome {
    Submitted,
    /// Planning or delivery failed before any Enter attempt. The caller may
    /// cold-fallback only if the pinned rollout also remained unchanged.
    NotSubmitted {
        error: String,
    },
    Cancelled,
    Unconfirmed {
        error: String,
        snapshot: PromptReadinessSnapshot,
    },
    /// The gate refused a pane write; nothing after it was sent or retried.
    Refused {
        run: host_input::InputRun,
    },
}

pub fn pane_looks_ready_for_codex_prompt(pane: &str) -> bool {
    Composer::parse(pane).prompt_ready()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexPaneBusySignal {
    Fresh,
    Idle,
    Expired,
    Unavailable,
}

fn prompt_ready_debug_tail(pane: &str) -> String {
    let mut lines = pane
        .lines()
        .rev()
        .take(PROMPT_READY_DEBUG_TAIL_LINES)
        .map(|line| line.trim_end_matches('\r'))
        .collect::<Vec<_>>();
    lines.reverse();
    let tail = lines.join("\n");
    crate::utils::format::safe_suffix(tail.trim(), PROMPT_READY_DEBUG_TAIL_BYTES).to_string()
}

fn validate_prompt_text(input: &str) -> Result<(), String> {
    // Block terminal control channels such as ESC bracketed-paste markers,
    // DEL, and C1 controls before either literal send or tmux paste-buffer
    // delivery can relay them into the hosted Codex TUI. Mirrors
    // claude_tui::input::validate_prompt_text.
    if input
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err("prompt contains unsupported terminal control characters".to_string());
    }
    Ok(())
}

fn validate_prompt_not_empty(input: &str) -> Result<(), String> {
    if input.trim().is_empty() {
        return Err("prompt must contain non-whitespace text".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const CODEX_ACTIVE_TURN_SIGNAL_FRESHNESS: std::time::Duration =
        std::time::Duration::from_secs(90);

    #[derive(Debug)]
    pub(crate) struct CodexPaneBusySignalTracker {
        last_marker: Option<String>,
        last_marker_changed_at: Option<std::time::Instant>,
        freshness: std::time::Duration,
    }

    impl Default for CodexPaneBusySignalTracker {
        fn default() -> Self {
            Self::with_freshness(CODEX_ACTIVE_TURN_SIGNAL_FRESHNESS)
        }
    }

    impl CodexPaneBusySignalTracker {
        pub(crate) fn with_freshness(freshness: std::time::Duration) -> Self {
            Self {
                last_marker: None,
                last_marker_changed_at: None,
                freshness,
            }
        }

        pub(crate) fn observe_capture_at(
            &mut self,
            pane: &str,
            observed_at: std::time::Instant,
        ) -> CodexPaneBusySignal {
            let Some(marker) = Composer::parse(pane).active_marker() else {
                self.last_marker = None;
                self.last_marker_changed_at = None;
                return CodexPaneBusySignal::Idle;
            };
            let marker = normalize_codex_active_turn_marker(marker);

            if self.last_marker.as_deref() != Some(marker.as_str()) {
                self.last_marker = Some(marker);
                self.last_marker_changed_at = Some(observed_at);
                return CodexPaneBusySignal::Fresh;
            }

            if self
                .last_marker_changed_at
                .is_some_and(|changed_at| observed_at.duration_since(changed_at) <= self.freshness)
            {
                CodexPaneBusySignal::Fresh
            } else {
                CodexPaneBusySignal::Expired
            }
        }
    }

    fn normalize_codex_active_turn_marker(marker: &str) -> String {
        let Some(open_paren) = marker.find('(') else {
            return marker.to_string();
        };
        let elapsed_start = open_paren + 1;
        let Some(separator_offset) = marker[elapsed_start..].find('•') else {
            return marker.to_string();
        };
        let elapsed_end = elapsed_start + separator_offset;
        let elapsed = marker[elapsed_start..elapsed_end].trim();
        if !codex_elapsed_time_component(elapsed) {
            return marker.to_string();
        }

        format!(
            "{}(<elapsed> {}",
            &marker[..open_paren],
            &marker[elapsed_end..]
        )
    }

    fn codex_elapsed_time_component(candidate: &str) -> bool {
        let mut rest = candidate;
        let mut components = 0;
        for suffix in ['h', 'm', 's'] {
            let digits = rest.chars().take_while(|ch| ch.is_ascii_digit()).count();
            if digits == 0 {
                continue;
            }
            let (number, after_number) = rest.split_at(digits);
            let Some(after_suffix) = after_number.strip_prefix(suffix) else {
                continue;
            };
            if number.parse::<u64>().is_err() {
                return false;
            }
            components += 1;
            rest = after_suffix.trim_start();
        }
        components > 0 && rest.is_empty()
    }

    fn pane_looks_ready_for_codex_prompt_with_ansi(pane: &str) -> bool {
        submission::prompt_readiness_from_ansi_pane(pane).0
    }

    // ------------------------------------------------------------------
    // plan_prompt_submit
    // ------------------------------------------------------------------

    // U-3+ Bare ESC / BEL / FF must all be rejected by the validator before
    // any tmux delivery — mirrors claude_tui::input coverage.
    #[test]
    fn bare_control_bytes_are_rejected() {
        for prompt in [
            "hello\u{1b}stop", // bare ESC
            "ring\u{07}bell",  // BEL
            "form\u{0c}feed",  // FF
            "hello\u{7f}",     // DEL
            "hello\u{85}",     // C1 NEXT LINE
        ] {
            let error = plan_prompt_submit(prompt).unwrap_err();
            assert_eq!(
                error,
                "prompt contains unsupported terminal control characters"
            );
        }
    }

    // U-5 8 KiB single-line prompt → Literal chunks bounded by
    // DEFAULT_LITERAL_CHUNK_CHARS, followed by Enter, reassembling
    // to the original input.
    #[test]
    fn chunks_8kib_single_line_into_literals_then_enter() {
        let prompt: String = std::iter::repeat('B').take(8 * 1024).collect();

        let actions = plan_prompt_submit(&prompt).unwrap();

        let (literal_actions, terminator) = actions.split_at(actions.len() - 1);
        assert_eq!(terminator, &[TuiInputAction::Enter]);
        assert!(!literal_actions.is_empty());

        let mut reassembled = String::with_capacity(prompt.len());
        for action in literal_actions {
            match action {
                TuiInputAction::Literal(chunk) => {
                    assert!(
                        chunk.chars().count() <= DEFAULT_LITERAL_CHUNK_CHARS,
                        "chunk over DEFAULT_LITERAL_CHUNK_CHARS: {} chars",
                        chunk.chars().count()
                    );
                    reassembled.push_str(chunk);
                }
                other => panic!("expected Literal chunk, got {other:?}"),
            }
        }
        assert_eq!(reassembled, prompt);
    }

    // ------------------------------------------------------------------
    // Readiness detector
    // ------------------------------------------------------------------

    /// Realistic Codex TUI bottom-of-pane snapshot when waiting for the
    /// user's next prompt. The composer is the rounded box; the footer
    /// hint sits under it.
    const CODEX_TUI_READY_PANE: &str = "\
some earlier output\n\
more output\n\
╭──────────────────────────────────────────────────────────────╮\n\
│ ▌                                                            │\n\
╰──────────────────────────────────────────────────────────────╯\n\
  Esc to interrupt   Ctrl+J newline   ⏎ send";

    #[test]
    fn codex_pane_busy_signal_expires_when_marker_stops_changing() {
        let started_at = std::time::Instant::now();
        let mut tracker =
            CodexPaneBusySignalTracker::with_freshness(std::time::Duration::from_millis(100));
        let busy = "• Working (5m 00s • esc to interrupt)";

        assert_eq!(
            tracker.observe_capture_at(busy, started_at),
            CodexPaneBusySignal::Fresh
        );
        assert_eq!(
            tracker.observe_capture_at(busy, started_at + std::time::Duration::from_millis(50)),
            CodexPaneBusySignal::Fresh
        );
        assert_eq!(
            tracker.observe_capture_at(busy, started_at + std::time::Duration::from_millis(101)),
            CodexPaneBusySignal::Expired
        );
        assert_eq!(
            tracker.observe_capture_at(
                "• Working (5m 01s • esc to interrupt)",
                started_at + std::time::Duration::from_millis(102),
            ),
            CodexPaneBusySignal::Expired,
            "elapsed-only marker changes must not reset freshness"
        );
        assert_eq!(
            tracker.observe_capture_at(
                "• Running tests (5m 02s • esc to interrupt)",
                started_at + std::time::Duration::from_millis(103),
            ),
            CodexPaneBusySignal::Fresh,
            "meaningful marker changes must reset freshness"
        );
        assert_eq!(
            tracker.observe_capture_at(CODEX_TUI_READY_PANE, started_at),
            CodexPaneBusySignal::Idle
        );
    }

    #[test]
    fn quoted_compact_prompt_with_status_footer_is_not_ready() {
        let pane = "\
The documentation example ends with:

> › Run /review on my current changes

  gpt-5.5 · gpt-5.5 xhigh · ~/.adk/release/workspaces/agentdesk · agentdesk · main";

        assert!(!pane_looks_ready_for_codex_prompt(pane));
    }

    #[test]
    fn codex_box_composer_with_text_is_ready() {
        let pane = "\
╭──────────────────────────────────────────────────────────────╮
│ hello world ▌                                                │
╰──────────────────────────────────────────────────────────────╯
  Esc to interrupt   Ctrl+J newline   ⏎ send";

        assert!(pane_looks_ready_for_codex_prompt(pane));
    }

    #[test]
    fn current_codex_idle_pane_accepts_dim_text() {
        let pane = include_str!("../../../tests/fixtures/tui_input/codex-idle-dim.ansi");
        let (marker, _) = submission::prompt_readiness_from_ansi_pane(pane);

        assert!(marker);
        assert!(pane_looks_ready_for_codex_prompt_with_ansi(pane));
    }

    // ------------------------------------------------------------------
    // Timeout policy
    // ------------------------------------------------------------------

    // ------------------------------------------------------------------
    // Cancellation contract (no tmux required — uses dead session name
    // and a pre-cancelled token to drive the wait loop deterministically).
    // ------------------------------------------------------------------

    // ------------------------------------------------------------------
    // Adversarial false-positive fixtures
    // ------------------------------------------------------------------

    #[test]
    fn copied_tui_frame_in_assistant_output_during_active_turn_is_not_ready() {
        // Model output literally copies a Codex TUI frame for documentation
        // purposes while the turn is still active. In a live Codex TUI the
        // composer/footer always anchor at the bottom of the pane; during an
        // active turn the bottom rows show the working/thinking status
        // instead. The detector must NOT confuse the embedded frame for
        // readiness when the bottom is occupied by status output.
        let pane = "\
Here's what the prompt looks like in Codex TUI:\n\
╭──────────────────────────────────────────────────────────────╮\n\
│ ▌ example prompt                                             │\n\
╰──────────────────────────────────────────────────────────────╯\n\
  Esc to interrupt   Ctrl+J newline   ⏎ send\n\
\n\
Continuing to work on your task — running tests now.\n\
⠙ Working...   tokens 1234   ctx 12%\n\
running cargo test ...\n\
test result: ok. 5 passed\n\
⠹ Working...   tokens 1456   ctx 13%\n\
finalising response";
        assert!(!pane_looks_ready_for_codex_prompt(pane));
    }
}
