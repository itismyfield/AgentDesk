use super::host_input;
pub use crate::services::tui_input::ansi::strip_ansi_escape_sequences;
pub use crate::services::tui_input::prompt_plan::{
    PromptReadinessSnapshot, TuiInputAction, plan_prompt_submit,
};

#[cfg(unix)]
pub mod compact;
mod composer_lock;
pub mod submission;
pub use submission::owned_prompt_plan;
mod herdr_cancel;
#[allow(unused_imports)]
pub use composer_lock::try_with_composer_mutation_lock;
pub(crate) use composer_lock::with_composer_mutation_lock;
pub use herdr_cancel::herdr_stop_modal;

pub const PROMPT_READY_CANCELLED_ERROR: &str = host_input::LEGACY_INPUT.cancelled();

pub fn is_prompt_ready_timeout_error(error: &str) -> bool {
    error.starts_with("timeout waiting for codex tui")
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tui_input::prompt_plan::DEFAULT_LITERAL_CHUNK_CHARS;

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
}
