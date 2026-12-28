use super::injected_prompt_policy::{
    self, InjectedPromptClass, format_ssh_direct_prompt_notification,
};
use super::observed_prompt_decision::relay_observed_prompt_injected_prompt_decision;

fn should_announce_input(prompt: &str) -> bool {
    let decision = relay_observed_prompt_injected_prompt_decision(prompt);
    decision.injected_class.is_human_active_turn()
        && !decision.local_only_slash
        && !injected_prompt_policy::is_agent_message_prompt(prompt)
}

pub fn input_notice_content(prompt: &str) -> Option<String> {
    should_announce_input(prompt).then(|| input_notice_line(prompt))
}

pub(crate) fn scheduled_input_notice_content(prompt: &str) -> Option<String> {
    should_announce_input(prompt).then(|| {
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
