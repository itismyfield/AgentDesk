use crate::services::discord::text_reply;

use poise::serenity_prelude as serenity;

use super::{Data, Error, check_owner, id_bridge, safety_refusal_card};

pub(super) async fn component(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
    clear_session: impl AsyncFnOnce() -> String,
) -> Result<bool, Error> {
    let Some((choice, clear)) = parse(&component.data.custom_id) else {
        return Ok(false);
    };
    let defer = serenity::CreateInteractionResponseMessage::new().ephemeral(true);
    component
        .create_response(ctx, serenity::CreateInteractionResponse::Defer(defer))
        .await?;
    let reply = if check_owner(id_bridge::user_id(component.user.id), &data.shared).await {
        apply(
            id_bridge::channel_id(component.channel_id),
            data,
            choice,
            clear,
            clear_session,
        )
        .await
    } else {
        "소유자만 선택할 수 있어요.".to_owned()
    };
    component
        .edit_response(ctx, text_reply::edit().content(reply))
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
    channel: crate::domain::ids::ChannelId,
    data: &Data,
    choice: uuid::Uuid,
    clear: bool,
    clear_session: impl AsyncFnOnce() -> String,
) -> String {
    let Some(retire) = safety_refusal_card::reset(channel.get(), Some(choice)) else {
        return "만료된 선택이에요.".to_owned();
    };
    retire.await;
    if !clear {
        #[cfg(unix)]
        crate::services::discord::router::message_handler::provider_dispatch::owner_wake(
            &data.shared,
            channel,
        );
        return "현재 세션을 유지했어요. 이어서 입력해 주세요.".to_owned();
    }
    clear_session().await
}
