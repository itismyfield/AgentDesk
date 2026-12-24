//! Discord side of a delegation: the accept card with its `[상태]`/`[중단]` controls, and the
//! click handler. Decisions live in `services::agents::delegation`.

use crate::services::discord::text_reply;

use poise::serenity_prelude as serenity;
use serde_json::Value;

use super::health::HealthRegistry;
use super::{Data, Error};
use crate::services::agents::delegation::{
    Actor, Click, Delegation, DelegationControl, StopFence, click_reply, parse_click,
    requester_agent,
};

pub(crate) async fn accept_card(
    pool: &sqlx::PgPool,
    registry: &HealthRegistry,
    delegation: &Delegation,
    worker_channel: u64,
    existing: Option<String>,
) -> Result<String, String> {
    if let Some(id) = existing {
        return Ok(id);
    }
    let id = post_accept_card(registry, delegation, worker_channel)
        .await?
        .to_string();
    crate::services::agents::delegation::keep_accept_card(pool, &delegation.origin, &id).await?;
    Ok(id)
}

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
    let content = format!(
        "📤 **보냄** · <#{}> → `{worker}`\n📨 **위임 접수** · <#{worker_channel}>\n-# origin `{id}`",
        origin.requester_channel
    );
    let buttons = vec![
        serenity::CreateButton::new(Click::Status.custom_id(origin))
            .label("상태")
            .style(serenity::ButtonStyle::Secondary),
        serenity::CreateButton::new(Click::Stop.custom_id(origin))
            .label("중단")
            .style(serenity::ButtonStyle::Danger),
    ];
    use sha2::{Digest, Sha256};
    let nonce = hex::encode(Sha256::digest(format!("delegation-accept:{}", origin.id())));
    super::http::send_components_with_nonce(
        &http,
        channel,
        &content,
        vec![serenity::CreateActionRow::Buttons(buttons)],
        Some(&nonce[..24]),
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
    let connect =
        super::thread_api::connect_source(&component.data.custom_id, component.channel_id)
            .is_some();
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
        let parent =
            super::session_runtime::checked_thread_parent(&ctx.http, component.channel_id).await;
        let resolved = match parent {
            Ok(parent) => {
                (origin.resolve(data.shared.pg_pool.as_ref()).await).map(|origin| (origin, parent))
            }
            Err(error) => Err(error.to_string()),
        };
        match resolved {
            Ok((origin, parent)) => {
                let actor = Actor::for_card_click(
                    config.as_deref(),
                    bot_owner,
                    component.user.id.get(),
                    component.channel_id,
                    parent,
                );
                click_reply(&Loopback(&data.shared), click, &origin, &actor).await
            }
            Err(error) => ["위임 카드를 읽지 못했습니다: ", &error].concat(),
        }
    } else {
        #[cfg(not(unix))]
        unreachable!("only delegation clicks are handled on this platform");
        #[cfg(unix)]
        super::subagent_card::connect(ctx, component).await
    };
    component
        .edit_response(ctx, text_reply::edit().content(reply))
        .await?;
    Ok(true)
}

/// The server's own input-result and channel turn cancel routes, called over loopback.
struct Loopback<'a>(&'a super::SharedData);

#[async_trait::async_trait]
impl DelegationControl for Loopback<'_> {
    async fn input_result(&self, agent_id: &str, origin_id: &str) -> Result<Value, String> {
        super::internal_api::get_input_result(agent_id, origin_id).await
    }

    async fn stop(
        &self,
        channel_id: &str,
        origin_id: &str,
        expected_execution_id: Option<&str>,
    ) -> Result<Value, String> {
        let pool = self.0.pg_pool.as_ref().ok_or("delegation unavailable")?;
        let fence = StopFence {
            expected_execution_id: expected_execution_id.map(str::to_string),
            requester_agent_id: requester_agent(pool, origin_id).await?,
            delegation_origin_id: origin_id.to_string(),
        };
        super::internal_api::stop_delegation(channel_id, &fence).await
    }
}
