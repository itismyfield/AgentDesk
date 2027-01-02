use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use poise::CreateReply;

use super::super::{Error, formatting::Context};
use super::provider_settings::usage_footer;

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub(crate) enum UsageFooterAction {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
}

/// /usage-footer [on|off] — 이 채널의 턴 푸터 쿼터 표시를 바꿉니다
#[poise::command(slash_command, rename = "usage-footer")]
pub(crate) async fn cmd_usage_footer(
    ctx: Context<'_>,
    #[description = "on / off (생략하면 토글)"] action: Option<UsageFooterAction>,
) -> Result<(), Error> {
    authorize_command!(ctx, "/usage-footer");
    let by = (ctx.id(), ids::channel_id(ctx.channel_id()));
    ctx.defer_ephemeral().await?;
    let requested = action.map(|action| matches!(action, UsageFooterAction::On));
    let notice = usage_footer(ctx.data().shared.pg_pool.as_ref(), by, requested).await;
    text_reply::send(ctx, CreateReply::default().content(notice).ephemeral(true)).await?;
    Ok(())
}
