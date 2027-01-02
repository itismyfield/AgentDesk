use super::super::{Error, check_auth, formatting::Context};
use super::mode_switch::{TuiMode, answer};
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::outbound::{bot_http::provider_http, channel::turn_io};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub enum SlashTuiMode {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
    #[name = "on-new"]
    OnNew,
}

impl From<SlashTuiMode> for TuiMode {
    fn from(mode: SlashTuiMode) -> Self {
        match mode {
            SlashTuiMode::On => Self::On,
            SlashTuiMode::Off => Self::Off,
            SlashTuiMode::OnNew => Self::OnNew,
        }
    }
}

#[doc = "채널이 화면(on)으로 답할지 공식 통신 방식(off)으로 답할지 정합니다"]
#[poise::command(slash_command, rename = "tuimode")]
pub(crate) async fn cmd_tuimode(
    ctx: Context<'_>,
    #[description = "on / off / on-new(agy 새 대화) (비우면 지금 모드)"] mode: Option<SlashTuiMode>,
) -> Result<(), Error> {
    let (user, data) = (ctx.author(), ctx.data());
    let author = ids::user_id(user.id);
    if !check_auth(author, &user.name, &data.shared, &data.token).await {
        return Ok(());
    }
    let channel = ids::channel_id(ctx.channel_id());
    log_command_received!(channel.get(), &user.name, "/tuimode");
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    let http = provider_http(&data.shared.http, ctx.serenity_context());
    let at = (turn_io(&http), channel, author, user.name.as_str());
    let defer = async { ctx.defer().await.map_err(Error::from) };
    answer(data, at, ctx.id(), mode.map(Into::into), defer, say).await
}
