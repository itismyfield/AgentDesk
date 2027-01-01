use super::super::cards::TaskCardEvent;
use super::*;

pub(super) fn observe(
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    injected_class: InjectedPromptClass,
) -> Option<TaskCardEvent> {
    if matches!(injected_class, InjectedPromptClass::TaskNotificationEvent) {
        Some(TaskCardEvent::from_task_prompt_with_source_event_id(
            channel_id.get(),
            &prompt.provider,
            &prompt.tmux_session_name,
            &prompt.prompt,
            prompt.source_event_id.as_deref(),
        ))
    } else if injected_class.is_subagent_notification_event() {
        Some(TaskCardEvent::from_subagent_prompt_with_source_event_id(
            channel_id.get(),
            &prompt.provider,
            &prompt.tmux_session_name,
            &prompt.prompt,
            prompt.source_event_id.as_deref(),
        ))
    } else {
        None
    }
}

pub(super) async fn deliver_notification(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    injected_class: InjectedPromptClass,
    event: &TaskCardEvent,
) {
    if matches!(injected_class, InjectedPromptClass::TaskNotificationEvent)
        && event.supports_footer_deferral()
    {
        let note = adk_runtime::services::tui_task_card::parse_task_notification(&prompt.prompt);
        #[cfg(unix)]
        if prompt.provider == "claude"
            && note.kind() == "subagent"
            && adk_runtime::services::tui_task_card::has_completion_body(&note)
            && note
                .status
                .as_deref()
                .is_some_and(super::super::subagent_events::notification_is_terminal)
            && note
                .agent_count
                .as_deref()
                .is_none_or(|n| n.parse() == Ok(1u64))
        {
            use crate::services::tui_prompt_dedupe::peek_tmux_runtime_binding;
            let path = match &prompt.hosted_source {
                Some(pin) => {
                    (shared.runtime_ports.observe)(shared, channel_id, &pin.source.path);
                    Some(pin.source.path.clone())
                }
                None => peek_tmux_runtime_binding(&prompt.tmux_session_name)
                    .map(|binding| binding.output_path.into()),
            };
            let id = prompt.source_event_id.as_deref();
            if let Some(path) = path
                && super::super::subagent_card::owns_notice(channel_id, path, id, &note).await
            {
                return;
            }
        }
        if note.is_background_status() {
            let event = &event.named();
            if let Err(error) =
                super::super::cards::record_footer_only(shared.pg_pool.as_ref(), event).await
            {
                tracing::warn!(
                    provider = %prompt.provider,
                    channel_id = channel_id.get(),
                    error = %error,
                    "failed to persist footer-owned task notification"
                );
                return;
            }
            if let Err(error) = event
                .enqueue_footer_only_marker(shared.pg_pool.as_ref())
                .await
            {
                tracing::warn!(channel_id = channel_id.get(), %error, "background completion outbox handoff failed");
            }
            return;
        }
    }

    if let Err(error) =
        (shared.messenger(channel_id).deliver_card)(shared, &prompt.provider, channel_id, event)
            .await
    {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            error = %error,
            "task-notification card authority could not confirm a card"
        );
    }
}
