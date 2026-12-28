use super::super::task_notification_delivery::TaskCardEvent;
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
    let footer_only = matches!(injected_class, InjectedPromptClass::TaskNotificationEvent)
        && event.supports_footer_deferral()
        && adk_runtime::services::discord::tui_task_card::parse_task_notification(&prompt.prompt)
            .is_background_status();
    if footer_only {
        let event = &event.named();
        if let Err(error) = super::super::task_notification_delivery::record_footer_only(
            shared.pg_pool.as_ref(),
            event,
        )
        .await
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

    if let Err(error) =
        notice_gateway::deliver_card(shared, &prompt.provider, channel_id, event).await
    {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            error = %error,
            "task-notification card authority could not confirm a card"
        );
    }
}
