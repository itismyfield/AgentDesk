use std::time::Duration;

#[cfg(unix)]
pub mod compact;
mod preparation_hold;
#[cfg(unix)]
pub use preparation_hold::EffectPhase;
pub use preparation_hold::PreparationHold;

pub use crate::services::tui_input::prompt_plan::{TuiInputAction, plan_prompt_submit};

pub(crate) const PASTE_STEP: &str = "paste-buffer";

pub(super) const POST_LITERAL_SETTLE: Duration = Duration::from_millis(200);
pub(super) const POST_PASTE_BUFFER_SETTLE: Duration = Duration::from_millis(200);

pub const FRESH_PROMPT_READY_TIMEOUT: Duration = Duration::from_secs(120);
pub use crate::services::tui_input::prompt_plan::FOLLOWUP_PROMPT_READY_TIMEOUT;
pub const PROMPT_READY_CANCELLED_ERROR: &str = super::host_input::LegacyInput::Claude.cancelled();
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptReadinessKind {
    FreshTurn,
    Followup,
    ProvenWarmFollowup,
    LocalControl,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub static FOLLOWUP_TIMEOUT_FOR_TESTS: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
    pub static FRESH_TIMEOUT_FOR_TESTS: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

fn followup_prompt_ready_timeout() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(timeout) = FOLLOWUP_TIMEOUT_FOR_TESTS.with(std::cell::Cell::get) {
        return timeout;
    }
    crate::config_live_reload::followup_prompt_ready_timeout(FOLLOWUP_PROMPT_READY_TIMEOUT)
}
fn fresh_prompt_ready_timeout() -> Duration {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(timeout) = FRESH_TIMEOUT_FOR_TESTS.with(std::cell::Cell::get) {
        return timeout;
    }
    FRESH_PROMPT_READY_TIMEOUT
}

impl PromptReadinessKind {
    fn timeout(self) -> Duration {
        match self {
            Self::FreshTurn => fresh_prompt_ready_timeout(),
            Self::Followup | Self::ProvenWarmFollowup | Self::LocalControl => {
                followup_prompt_ready_timeout()
            }
        }
    }
}

pub(super) fn literal_action_needs_post_settle(
    current: &TuiInputAction,
    next: Option<&TuiInputAction>,
) -> bool {
    matches!(
        (current, next),
        (TuiInputAction::Literal(_), Some(TuiInputAction::Enter))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_literal_settles_before_enter() {
        let actions = plan_prompt_submit("abc").unwrap();
        assert_eq!(actions.last(), Some(&TuiInputAction::Enter));
        assert!(literal_action_needs_post_settle(
            &actions[actions.len() - 2],
            actions.last(),
        ));
        assert!(POST_LITERAL_SETTLE > Duration::ZERO);
    }

    #[test]
    fn empty_prompt_is_rejected() {
        let error = plan_prompt_submit("").unwrap_err();

        assert_eq!(error, "prompt must contain non-whitespace text");
    }

    #[test]
    fn prompt_rejects_terminal_control_characters() {
        for prompt in [
            "hello\u{1b}[201~",
            "ring\u{07}bell",
            "form\u{0c}feed",
            "hello\u{1b}stop",
            "hello\u{7f}",
            "hello\u{85}",
        ] {
            let error = plan_prompt_submit(prompt).unwrap_err();

            assert_eq!(
                error,
                "prompt contains unsupported terminal control characters"
            );
        }
    }

    #[test]
    fn prompt_submit_preserves_emoji_and_korean_in_literal_chunk() {
        let prompt = "안녕👋 코드 분석";

        let actions = plan_prompt_submit(prompt).unwrap();

        assert_eq!(
            actions,
            vec![
                TuiInputAction::Literal(prompt.to_string()),
                TuiInputAction::Enter,
            ]
        );
    }
}
