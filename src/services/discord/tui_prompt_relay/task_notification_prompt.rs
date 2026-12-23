//! Prompt-side task-card observation and bot selection (#4055).
//!
//! The giant relay root delegates task-specific durable state here. The
//! terminal sink remains the promotion authority whenever a footer-only event
//! later produces user-visible assistant text.

use super::super::task_notification_delivery::TaskCardEvent;
use super::*;

/// Capture and bridge task semantics before any Discord bot lookup. A bot
/// outage therefore cannot erase the durable event/context that the sink can
/// promote on response delivery.
pub(super) fn observe(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    injected_class: InjectedPromptClass,
) -> Option<TaskCardEvent> {
    if matches!(injected_class, InjectedPromptClass::TaskNotificationEvent) {
        shared
            .ui
            .placeholder_live_events
            .bridge_task_notification_xml(channel_id, &prompt.prompt);
        Some(
            TaskCardEvent::from_task_prompt_with_source_event_id(
                channel_id.get(),
                &prompt.provider,
                &prompt.tmux_session_name,
                &prompt.prompt,
                prompt.source_event_id.as_deref(),
            ),
        )
    } else if injected_class.is_subagent_notification_event() {
        Some(
            TaskCardEvent::from_subagent_prompt_with_source_event_id(
                channel_id.get(),
                &prompt.provider,
                &prompt.tmux_session_name,
                &prompt.prompt,
                prompt.source_event_id.as_deref(),
            ),
        )
    } else {
        None
    }
}

pub(super) async fn resolve_gate(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    injected_class: InjectedPromptClass,
    lease: &ExternalInputRelayLease,
    event: Option<&TaskCardEvent>,
) -> Option<Arc<serenity::Http>> {
    let Some(event) = event else {
        return legacy_notify_gate(shared, prompt, channel_id, lease).await;
    };

    let footer_only = matches!(injected_class, InjectedPromptClass::TaskNotificationEvent)
        && event.supports_footer_deferral()
        && matches!(
            shared
                .ui
                .placeholder_live_events
                .task_notification_display_policy_for_mode(
                    channel_id,
                    &prompt.prompt,
                    super::super::single_message_panel::footer_mode_enabled(
                        super::super::single_message_panel::enabled(),
                    ),
                ),
            super::super::placeholder_live_events::TaskCompletionDisplayPolicy::FooterOnly
        );
    if footer_only {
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
            return None;
        }
        if let Err(error) = event
            .enqueue_footer_only_marker(shared.pg_pool.as_ref())
            .await
        {
            tracing::warn!(channel_id = channel_id.get(), %error, "background completion outbox handoff failed");
            return None;
        }
        return None;
    }

    let registry = shared.health_registry();
    let notify_role = crate::domain::bot_role::UtilityBotRole::Notify;
    let notify_http = if let Some(registry) = registry.as_ref() {
        match super::super::health::resolve_utility_bot_http(registry.as_ref(), notify_role).await {
            Ok(http) => Some(http),
            Err((status, body)) => {
                tracing::warn!(
                    provider = %prompt.provider,
                    channel_id = channel_id.get(),
                    status = %status,
                    body = %body,
                    "notify bot unavailable while resolving TUI task card"
                );
                None
            }
        }
    } else {
        None
    };
    let provider_http = shared.serenity_http_or_token_fallback();
    let clients = super::super::task_notification_delivery::CardDeliveryClients::new(
        notify_http
            .map(|http| {
                super::super::task_notification_delivery::CardBot::new(notify_role.alias(), http)
            })
            .into_iter()
            .chain(provider_http.map(|http| {
                super::super::task_notification_delivery::CardBot::new(
                    super::super::task_notification_delivery::provider_bot_key(&prompt.provider),
                    http,
                )
            })),
    );
    let transport =
        super::super::task_notification_delivery::DiscordTaskCardTransport::new(shared.clone());
    let outcome = match super::super::task_notification_delivery::ensure_card_with_shared(
        shared.as_ref(),
        &clients,
        &transport,
        event,
        super::super::task_notification_delivery::EnsureIntent::Observation,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            tracing::warn!(
                provider = %prompt.provider,
                channel_id = channel_id.get(),
                error = %error,
                "task-notification card authority could not confirm a card"
            );
            return None;
        }
    };
    shared
        .ui
        .placeholder_live_events
        .claim_terminal_slot_for_card(channel_id, event.kind(), event.tool_use_id());
    if injected_class.is_subagent_notification_event()
        || outcome.disposition != super::super::task_notification_delivery::CardDisposition::Created
    {
        return None;
    }
    let Some(http) = clients.by_key(&outcome.bot_key).map(|bot| bot.http.clone()) else {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            task_card_bot = %outcome.bot_key,
            "confirmed task card's pinned bot disappeared from the local client set"
        );
        return None;
    };
    Some(http)
}

async fn legacy_notify_gate(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
    lease: &ExternalInputRelayLease,
) -> Option<Arc<serenity::Http>> {
    let Some(result) = channel_provider_http(shared, &prompt.provider, channel_id).await else {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            turn_id = lease.turn_id.as_deref().unwrap_or(""),
            session_key = lease.session_key.as_deref().unwrap_or(""),
            relay_owner = lease.relay_owner.as_str(),
            runtime_kind = lease.runtime_kind.map(RuntimeHandoffKind::as_str).unwrap_or("unknown"),
            "skipping SSH-direct TUI prompt notify; health registry unavailable"
        );
        return None;
    };
    match result {
            Ok(http) => Some(http),
            Err(error) => {
                tracing::warn!(provider = %prompt.provider, channel_id = channel_id.get(), %error,
                "skipping input status notice; channel provider unavailable");
                None
            }
    }
}


pub(super) async fn channel_provider_http(
    shared: &SharedData,
    provider: &str,
    channel_id: ChannelId,
) -> Option<Result<Arc<serenity::Http>, String>> {
    let registry = crate::services::discord::health::registry_for(shared)?;
    let provider = ProviderKind::from_str_or_unsupported(provider);
    Some(super::super::session_notice::provider_http(registry.as_ref(), &provider, channel_id).await)
}
