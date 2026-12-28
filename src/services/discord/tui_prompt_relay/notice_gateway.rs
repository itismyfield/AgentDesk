use poise::serenity_prelude as serenity;

use super::super::task_notification_delivery::{CardBot, CardEnsureError, TaskCardEvent};
use super::*;

fn sender(http: Arc<serenity::Http>) -> NoticeSender {
    Box::new(move |channel, content| {
        let http = http.clone();
        Box::pin(async move {
            super::super::http::dispatch_channel_message(
                &http,
                channel,
                serenity::CreateMessage::new().content(content),
            )
            .await
            .map(|message| super::super::id_bridge::message_id(message.id))
            .map_err(|error| error.to_string())
        })
    })
}

pub(super) fn fallback_notice_sender(
    cache: &super::super::RuntimeHttpCache,
) -> Option<NoticeSender> {
    cache.bot().map(sender)
}

pub(super) async fn deliver_card(
    shared: &Arc<SharedData>,
    provider: &str,
    channel_id: ChannelId,
    event: &TaskCardEvent,
) -> Result<(), CardEnsureError> {
    let registry = shared.health_registry();
    let notify_role = crate::domain::bot_role::UtilityBotRole::Notify;
    let notify_http = if let Some(registry) = registry.as_ref() {
        match registry.bots().resolve_utility_bot_http(notify_role) {
            Ok(post) => Some(post),
            Err((status, body)) => {
                tracing::warn!(
                    %provider,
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
    let (clients, transport) =
        super::super::task_notification_delivery::DiscordTaskCardTransport::new(
            shared.clone(),
            notify_http
                .map(|http| (CardBot::new(notify_role.alias()), http))
                .into_iter()
                .chain(provider_http.map(|http| {
                    (
                        CardBot::new(super::super::task_notification_delivery::provider_bot_key(
                            provider,
                        )),
                        http,
                    )
                })),
        );
    super::super::task_notification_delivery::ensure_card_with_shared(
        shared.as_ref(),
        &clients,
        &transport,
        &event.named(),
    )
    .await?;
    Ok(())
}

pub(super) async fn notify_sender(
    shared: &Arc<SharedData>,
    prompt: &ObservedTuiPrompt,
    channel_id: ChannelId,
) -> Option<NoticeSender> {
    let Some(result) = channel_provider_sender(shared, &prompt.provider, channel_id).await else {
        tracing::warn!(
            provider = %prompt.provider,
            channel_id = channel_id.get(),
            "skipping SSH-direct TUI prompt notify; health registry unavailable"
        );
        return None;
    };
    match result {
        Ok(post) => Some(post),
        Err(error) => {
            tracing::warn!(provider = %prompt.provider, channel_id = channel_id.get(), %error,
                "skipping input status notice; channel provider unavailable");
            None
        }
    }
}

pub(super) async fn channel_provider_sender(
    shared: &SharedData,
    provider: &str,
    channel_id: ChannelId,
) -> Option<Result<NoticeSender, String>> {
    let registry = shared.health_registry()?;
    let provider = ProviderKind::from_str_or_unsupported(provider);
    Some(
        super::super::outbound::send_gate::provider_http(registry.as_ref(), &provider, channel_id)
            .await
            .map(sender),
    )
}
