//! Discord side of a delegation: the accept card with its `[상태]`/`[중단]` controls, and the
//! click handler. Decisions live in `services::agents::delegation`.

use poise::serenity_prelude as serenity;
use serde_json::Value;

use super::health::HealthRegistry;
use super::{Data, Error};
use crate::services::agents::delegation::{
    Actor, Click, Delegation, DelegationControl, click_reply, parse_click,
};

pub(crate) async fn attach_accept_card(
    registry: &HealthRegistry,
    delegation: &Delegation,
    channel: u64,
    value: &mut Value,
) {
    use serde_json::json;
    value["origin_id"] = json!(delegation.origin.id());
    value["accept_card"] = match post_accept_card(registry, delegation, channel).await {
        Ok(message_id) => json!({"message_id": message_id.to_string()}),
        Err(error) => json!({"error": error}),
    };
}

/// Posts the accept card into the requesting channel through the bot that runs that channel,
/// whatever its provider, so the clicks come back to this server's handler.
pub(crate) async fn post_accept_card(
    registry: &HealthRegistry,
    delegation: &Delegation,
    worker_channel: u64,
) -> Result<u64, String> {
    let origin = &delegation.origin;
    let channel = serenity::ChannelId::new(origin.requester_channel);
    let http =
        super::session_notice::provider_http(registry, &delegation.requester_provider, channel)
            .await?;
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    let content = format!("📨 **위임 접수** · `{worker}` → <#{worker_channel}>\n-# origin `{id}`");
    let buttons = vec![
        serenity::CreateButton::new(Click::Status.custom_id(origin))
            .label("상태")
            .style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(Click::Stop.custom_id(origin))
            .label("중단")
            .style(serenity::ButtonStyle::Danger),
    ];
    super::http::send_channel_message_with_components(
        &http,
        channel,
        &content,
        vec![serenity::CreateActionRow::Buttons(buttons)],
    )
    .await
    .map(|message| message.id.get())
    .map_err(|error| error.to_string())
}

/// Answers a delegation card click privately; any other component goes to the next handler.
pub(super) async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    let delegation = parse_click(&component.data.custom_id);
    #[cfg(unix)]
    let connect = component.data.custom_id == super::subagent_card::CONNECT;
    #[cfg(not(unix))]
    let connect = false;
    if delegation.is_none() && !connect {
        return Ok(false);
    }
    let defer = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Defer(defer))
        .await?;
    let reply = if let Some((click, origin)) = delegation {
        let bot_owner = data.shared.settings.read().await.owner_user_id;
        let config = crate::config::snapshot();
        let actor = Actor::for_card_click(
            config.as_deref(),
            bot_owner,
            component.user.id.get(),
            component.channel_id,
        );
        match origin.resolve(data.shared.pg_pool.as_ref()).await {
            Ok(origin) => click_reply(&Loopback, click, &origin, &actor).await,
            Err(error) => ["위임 카드를 읽지 못했습니다: ", &error].concat(),
        }
    } else {
        #[cfg(not(unix))]
        unreachable!("only delegation clicks are handled on this platform");
        #[cfg(unix)]
        super::subagent_card::connect(ctx, component).await
    };
    component
        .edit_response(ctx, serenity::EditInteractionResponse::new().content(reply))
        .await?;
    Ok(true)
}

/// The server's own input-result and channel turn cancel routes, called over loopback.
struct Loopback;

#[async_trait::async_trait]
impl DelegationControl for Loopback {
    async fn input_result(&self, agent_id: &str, origin_id: &str) -> Result<Value, String> {
        super::internal_api::get_input_result(agent_id, origin_id).await
    }

    async fn stop(&self, channel_id: &str) -> Result<Value, String> {
        super::internal_api::cancel_channel_turn(channel_id).await
    }
}
