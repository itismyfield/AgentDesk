use poise::serenity_prelude as serenity;

use super::commands::ClearCommand;
use super::{Data, Error, check_owner, safety_refusal_card};

pub(super) async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    let Some((choice, clear)) = parse(&component.data.custom_id) else {
        return Ok(false);
    };
    let defer = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Defer(defer))
        .await?;
    let reply = if check_owner(component.user.id, &data.shared).await {
        apply(ctx, component, data, choice, clear).await
    } else {
        "소유자만 선택할 수 있어요.".to_owned()
    };
    component
        .edit_response(ctx, serenity::EditInteractionResponse::new().content(reply))
        .await?;
    Ok(true)
}

fn parse(custom_id: &str) -> Option<(uuid::Uuid, bool)> {
    let (choice, action) = custom_id.strip_prefix("sr:")?.split_once(':')?;
    let clear = match action {
        "clear" => true,
        "continue" => false,
        _ => return None,
    };
    Some((choice.parse().ok()?, clear))
}

async fn apply(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
    choice: uuid::Uuid,
    clear: bool,
) -> String {
    let (channel, message) = (component.channel_id, component.message.id);
    let open = safety_refusal_card::take(channel.get(), choice);
    let retire = super::http::edit_channel_message_with_components;
    if let Err(error) = retire(&ctx.http, channel, message, None, Vec::new()).await {
        tracing::warn!(%channel, %error, "safety refusal card buttons not removed");
    }
    if !open {
        return "만료된 선택이에요.".to_owned();
    }
    if !clear {
        #[cfg(unix)]
        (data.shared.router_ports.owner_wake)(&data.shared, channel);
        return "현재 세션을 유지했어요. 이어서 입력해 주세요.".to_owned();
    }
    let (shared, provider) = (&data.shared, &data.provider);
    let cleared = ClearCommand::Slash
        .run(&ctx.http, shared, provider, channel, component.user.id)
        .await;
    match cleared {
        Ok(report) if report.confirmed() => report.reply(),
        _ => "세션 초기화를 확인하지 못했어요. 직접 `/clear`를 입력해 주세요.".to_owned(),
    }
}
