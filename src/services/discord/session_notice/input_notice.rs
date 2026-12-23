//! Input notice text the writer renders for a human prompt it observed.

use super::injected_prompt_policy::{
    self, InjectedPromptClass, format_ssh_direct_prompt_notification,
};
use super::input_notice_memo;
use super::observed_prompt_decision::observed_prompt_decision_with;
use crate::services::tui_prompt_dedupe::starts_with_xmlish_tag;

/// Shares the live human-only policy and renderer with transcript projections.
pub fn input_notice_content(prompt: &str) -> Option<String> {
    input_notice_memo::content(prompt, |prompt, opens_inject| {
        let class = injected_prompt_policy::classify_injected_prompt_with(prompt, opens_inject);
        let decision = observed_prompt_decision_with(prompt, class);
        (decision.injected_class.is_human_active_turn()
            && !decision.local_only_slash
            && !starts_with_xmlish_tag(prompt, "agent-message"))
        .then(|| input_notice_line(prompt))
    })
}
#[cfg(any(test, feature = "test-support"))]
pub use input_notice_memo::RUNS as INPUT_NOTICE_RUNS;

/// The same notice for a scheduled-task fire the writer read off its own row.
pub(crate) fn scheduled_input_notice_content(prompt: &str) -> Option<String> {
    input_notice_content(prompt).map(|_| {
        injected_prompt_policy::format_direct_prompt_notification(
            InjectedPromptClass::ScheduledPrompt,
            "claude",
            "",
            prompt,
        )
    })
}

pub fn input_notice_line(text: &str) -> String {
    format_ssh_direct_prompt_notification("claude", "", text)
}
