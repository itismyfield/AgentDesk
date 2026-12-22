use std::sync::Arc;

use adk_discord::services::discord::native_owners::ChannelOwner;
use adk_discord::services::discord::safety_refusal_card;
use poise::serenity_prelude as serenity;

use super::commands::{ClearCommand, ClearStage, EXPIRED_CLEAR_CHOICE};
use super::{Data, Error, SharedData, check_owner};
use crate::services::provider::ProviderKind;

#[derive(Clone, Copy)]
enum Choice {
    Clear,
    Continue,
}

fn parse(custom_id: &str) -> Option<(uuid::Uuid, Choice)> {
    let (id, action) = custom_id.strip_prefix("sr:")?.split_once(':')?;
    let choice = match action {
        "clear" => Choice::Clear,
        "continue" => Choice::Continue,
        _ => return None,
    };
    Some((uuid::Uuid::parse_str(id).ok()?, choice))
}

fn opened_owner(shared: &SharedData, channel: serenity::ChannelId) -> Option<Arc<ChannelOwner>> {
    shared
        .restart
        .native_channel_owners
        .get()?
        .opened(channel.get())
}

pub(super) fn reset_channel(
    http: &Arc<serenity::Http>,
    shared: &SharedData,
    channel: serenity::ChannelId,
) {
    if let Some(owner) = opened_owner(shared, channel) {
        safety_refusal_card::reset(Some(http.clone()), channel, &owner);
    }
}

pub(super) async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !component.data.custom_id.starts_with("sr:") {
        return Ok(false);
    }
    let defer = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Defer(defer))
        .await?;
    let reply = apply(&ctx.http, component, data).await;
    component
        .edit_response(ctx, serenity::EditInteractionResponse::new().content(reply))
        .await?;
    Ok(true)
}

async fn apply(
    http: &Arc<serenity::Http>,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> String {
    const CLEAR_FAILED: &str =
        "새 세션으로 전환한 것을 확인하지 못했어요. 잠시 후 다시 시도해 주세요.";

    let shared = &data.shared;
    if !check_owner(component.user.id, shared).await {
        return "이 선택지는 봇 소유자만 사용할 수 있어요.".into();
    }
    let channel = component.channel_id;
    if data.provider != ProviderKind::Claude
        || shared.provider != ProviderKind::Claude
        || component.message.channel_id != channel
        || !matches!(
            &component.data.kind,
            serenity::ComponentInteractionDataKind::Button
        )
    {
        return EXPIRED_CLEAR_CHOICE.into();
    }
    let Some((id, choice)) = parse(&component.data.custom_id) else {
        return EXPIRED_CLEAR_CHOICE.into();
    };
    let Some(owner) = opened_owner(shared, channel) else {
        return EXPIRED_CLEAR_CHOICE.into();
    };
    let Some(claim) = safety_refusal_card::claim(&owner, id, component.message.id) else {
        return EXPIRED_CLEAR_CHOICE.into();
    };
    match choice {
        Choice::Continue => {
            if !claim.complete(Some(http.clone()), channel) {
                return EXPIRED_CLEAR_CHOICE.into();
            }
            (shared.router_ports.owner_wake)(shared, channel);
            "현재 세션을 유지했어요. 새 메시지를 보내 이어갈 수 있어요.".into()
        }
        Choice::Clear => match ClearCommand::SafetyRefusal
            .run_guarded(
                http,
                shared,
                &data.provider,
                channel,
                component.user.id,
                Some(&|stage| match stage {
                    ClearStage::Check => claim.is_current(),
                    ClearStage::Commit(target) => claim.authorize_commit(target),
                }),
            )
            .await
        {
            Ok(report) if report.confirmed() => report.reply(),
            Ok(_) if !claim.is_current() => EXPIRED_CLEAR_CHOICE.into(),
            Ok(report) => match report.warning() {
                Some(warning) => format!("{CLEAR_FAILED}\n{warning}"),
                None => CLEAR_FAILED.into(),
            },
            Err(error) if error.to_string() == EXPIRED_CLEAR_CHOICE => EXPIRED_CLEAR_CHOICE.into(),
            Err(error) => {
                tracing::error!(channel_id = channel.get(), %error, "safety refusal clear failed");
                CLEAR_FAILED.into()
            }
        },
    }
}
