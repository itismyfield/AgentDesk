use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod store;
#[cfg(feature = "test-support")]
pub mod store;

crate::router_upper_measure_visibility! { [], pub(in crate::services::discord), fn render(context: &RetryPromptContext) -> Option<String> {
    if !context.may_select() {
        return context.raw.clone();
    }
    let mut reply = context.raw.clone();
    for block in [
        context
            .selected
            .recovery
            .as_deref()
            .and_then(super::format_session_retry_context),
        context
            .selected
            .feedback
            .as_deref()
            .and_then(super::format_voluntary_feedback_reminder),
        context
            .selected
            .wip
            .as_deref()
            .and_then(super::format_turn_end_wip_warning_injection),
    ] {
        reply = super::merge_reply_contexts(reply, block);
    }
    reply
}
}

#[cfg(test)]
mod tests;
