//! Discord side of a delegation: the accept card with its `[상태]`/`[중단]` controls, and the
//! click handler. Decisions live in `services::agents::delegation`.

use crate::services::discord::text_reply;

use poise::serenity_prelude as serenity;
use serde_json::{Value, json};

use super::health::HealthRegistry;
use super::{Data, Error};
use crate::services::agents::delegation::{
    Actor, Click, Delegation, DelegationControl, click_reply, parse_click,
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
                click_reply(&Loopback, click, &origin, &actor).await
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

struct Loopback;

#[async_trait::async_trait]
impl DelegationControl for Loopback {
    async fn input_result(&self, agent_id: &str, origin_id: &str) -> Result<Value, String> {
        super::internal_api::get_input_result(agent_id, origin_id).await
    }

    async fn stop(
        &self,
        _channel_id: &str,
        origin_id: &str,
        _expected_execution_id: Option<&str>,
    ) -> Result<Value, String> {
        let id = format!("delegation:{origin_id}");
        let answer = super::internal_api::stop_automation(&id).await?;
        let results = answer["results"].as_array().into_iter().flatten();
        let refused = results.clone().find(|r| r["result"] == "failed");
        let own = results.clone().find(|r| r["id"] == id.as_str());
        Ok(match (refused, own) {
            (Some(refused), _) => json!({"turn_status": "refused", "reason": refused["reason"]}),
            (None, Some(own)) if own["result"] == "already_ended" => {
                json!({"turn_status": "refused", "reason": "delegation_already_ended"})
            }
            (None, Some(own)) => json!({"turn_status": own["result"]}),
            (None, None) => json!({"turn_status": "refused", "reason": "result_missing"}),
        })
    }
}
