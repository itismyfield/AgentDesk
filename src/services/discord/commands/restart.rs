use crate::domain::ids::ChannelId;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use poise::serenity_prelude as serenity;

use super::super::{Data, Error, check_auth, formatting::Context};

use super::channel_restart::restart_channel;
#[cfg(unix)]
use super::channel_restart::switch_terminal;

#[doc = "현재 대화 세션을 다시 시작합니다"]
#[poise::command(slash_command, rename = "restart")]
pub(crate) async fn cmd_restart(ctx: Context<'_>) -> Result<(), Error> {
    let command_name = "/restart";
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    restart_channel(
        ctx.data(),
        ids::channel_id(ctx.channel_id()),
        (user_name, command_name, ctx.id()),
        say,
    )
    .await
}

pub(super) async fn run_text_restart(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
) -> Result<(), Error> {
    let say = |text: String| async move {
        crate::services::chat::http::send_channel_message_reply(&ctx.http, msg, text)
            .await
            .map(|_| ())
            .map_err(Error::from)
    };
    restart_channel(
        data,
        channel_id,
        (&msg.author.name, "!restart", msg.id.get()),
        say,
    )
    .await
}

use crate::domain::host_observation::hosted_kinds;

pub(crate) fn cmd_terminal() -> poise::Command<Data, Error> {
    let mut command = terminal();
    let labels: Vec<_> = hosted_kinds().map(|kind| kind.label()).collect();
    let names = labels.join(" / ");
    command.description = Some(format!("이 채널의 터미널 엔진({names})을 바꿉니다").into());
    let option = &mut command.parameters[0];
    option.description = Some(names.into());
    option.type_setter = Some(|o| o.kind(serenity::CommandOptionType::Integer));
    option.choices = labels
        .into_iter()
        .map(|name| poise::CommandParameterChoice {
            name: name.into(),
            localizations: Default::default(),
            __non_exhaustive: (),
        })
        .collect();
    command
}

#[poise::command(slash_command)]
async fn terminal(ctx: Context<'_>, engine: usize) -> Result<(), Error> {
    let engine = hosted_kinds()
        .nth(engine)
        .ok_or("선택한 터미널을 찾지 못했어요.")?;
    authorize_command!(ctx, "/terminal");
    ctx.defer().await?;
    let say = |text: String| async move { text_reply::say(ctx, text).await.map_err(Error::from) };
    choose_terminal(
        ctx.data(),
        ids::channel_id(ctx.channel_id()),
        engine.label(),
        (&ctx.id().to_string(), &ctx.author().name),
        say,
    )
    .await
}

pub(super) async fn run_text_terminal(
    ctx: &serenity::Context,
    msg: &serenity::Message,
    data: &Data,
    channel_id: ChannelId,
    engine: &str,
) -> Result<(), Error> {
    let say = |text: String| async move {
        crate::services::chat::http::send_channel_message_reply(&ctx.http, msg, text)
            .await
            .map(|_| ())
            .map_err(Error::from)
    };
    let by = (&*msg.id.get().to_string(), msg.author.name.as_str());
    choose_terminal(data, channel_id, engine, by, say).await
}

async fn choose_terminal<SayFut: Future<Output = Result<(), Error>>>(
    data: &Data,
    channel_id: ChannelId,
    engine: &str,
    by: (&str, &str),
    say: impl Fn(String) -> SayFut,
) -> Result<(), Error> {
    #[cfg(unix)]
    return switch_terminal(data, channel_id, engine, by, say).await;
    #[cfg(not(unix))]
    {
        let _ = (data, channel_id, by);
        say(format!("이 플랫폼에는 {engine}이(가) 없어요.")).await
    }
}
