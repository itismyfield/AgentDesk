use super::super::{Error, formatting::Context};
use super::config::feature_target;
use super::fast_mode_save::fast_save_notice;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::provider_http;
use crate::services::chat::outbound::channel::turn_io;

#[doc = "현재 대화의 빠른 모드를 켜거나 꺼요"]
#[poise::command(slash_command, rename = "fast")]
pub(crate) async fn cmd_fast(ctx: Context<'_>) -> Result<(), Error> {
    authorize_command!(ctx, "/fast");

    let channel_id = ids::channel_id(ctx.channel_id());
    let (effective_provider, _) = feature_target(ctx).await;
    if let Err(reason) = effective_provider.session_feature(|f| f.fast) {
        text_reply::say(ctx, reason).await?;
        return Ok(());
    }

    ctx.defer().await?;
    let notice = fast_save_notice(
        &ctx.data().shared,
        &ctx.data().token,
        (ctx.id(), channel_id),
        &effective_provider,
        ctx.data().shared.feature_command_channel_id(
            &turn_io(&provider_http(
                &ctx.data().shared.http,
                ctx.serenity_context(),
            )),
            channel_id,
        ),
    )
    .await;
    text_reply::say(ctx, notice.unwrap_or_else(text_reply::command_reason)).await?;
    Ok(())
}
