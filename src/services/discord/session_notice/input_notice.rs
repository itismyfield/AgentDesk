use super::injected_prompt_policy::{
    self, InjectedPromptClass, format_ssh_direct_prompt_notification,
};
use super::observed_prompt_decision::observed_prompt_decision_with;

pub fn input_notice_content(prompt: &str) -> Option<String> {
    let class = injected_prompt_policy::classify_injected_prompt(prompt);
    let decision = observed_prompt_decision_with(prompt, class);
    (decision.injected_class.is_human_active_turn()
        && !decision.local_only_slash
        && !injected_prompt_policy::is_agent_message_prompt(prompt))
    .then(|| input_notice_line(prompt))
}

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
