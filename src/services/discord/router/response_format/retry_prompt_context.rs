use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

pub(in crate::services::discord) mod store;

pub(in crate::services::discord) fn render(context: &RetryPromptContext) -> Option<String> {
    if !context.may_select() {
        return context.raw.clone();
    }
    let wip = context
        .selected
        .wip
        .as_deref()
        .and_then(super::format_turn_end_wip_warning_injection);
    super::merge_reply_contexts(context.raw.clone(), wip)
}
