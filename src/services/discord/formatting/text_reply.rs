use std::sync::atomic::Ordering;

use poise::{CreateReply, serenity_prelude as discord};

use super::Context;
use crate::services::discord::http::dispatch_channel_message;
use crate::services::discord::id_bridge::channel_id;

pub(in crate::services::discord) fn command_reason(error: impl std::fmt::Display) -> String {
    let detail = error.to_string();
    if detail.chars().any(|ch| ('가'..='힣').contains(&ch)) {
        return detail;
    }
    tracing::warn!(%detail, "Discord command refused");
    "내부 오류가 발생했어요. 잠시 뒤 다시 시도해 주세요".into()
}

pub fn response() -> discord::CreateInteractionResponseMessage {
    discord::CreateInteractionResponseMessage::new()
        .flags(discord::InteractionResponseFlags::SUPPRESS_EMBEDS)
}

pub fn followup() -> discord::CreateInteractionResponseFollowup {
    discord::CreateInteractionResponseFollowup::new().flags(discord::MessageFlags::SUPPRESS_EMBEDS)
}

pub fn edit() -> discord::EditInteractionResponse {
    discord::EditInteractionResponse::new().flags(discord::MessageFlags::SUPPRESS_EMBEDS)
}

pub enum Sent<'a> {
    Posted(discord::MessageId),
    Initial(&'a discord::CommandInteraction, &'a discord::Http),
    Autocomplete,
}

impl Sent<'_> {
    pub async fn id(self) -> discord::Result<discord::MessageId> {
        match self {
            Self::Posted(id) => Ok(id),
            Self::Initial(interaction, http) => Ok(interaction.get_response(http).await?.id),
            Self::Autocomplete => Err(discord::Error::Other("autocomplete has no message ID")),
        }
    }
}

pub async fn say(ctx: Context<'_>, text: impl Into<String>) -> discord::Result<()> {
    send(ctx, CreateReply::default().content(text)).await?;
    Ok(())
}

pub async fn send(ctx: Context<'_>, reply: CreateReply) -> discord::Result<Sent<'_>> {
    let reply = ctx.reply_builder(reply);
    let http = ctx.http();
    match ctx {
        poise::Context::Prefix(prefix) => {
            let builder = reply.to_prefix(prefix.msg.into());
            let sent =
                dispatch_channel_message(http, channel_id(prefix.msg.channel_id), builder).await?;
            Ok(Sent::Posted(sent.id))
        }
        poise::Context::Application(app)
            if app.interaction_type == poise::CommandInteractionType::Autocomplete =>
        {
            Ok(Sent::Autocomplete)
        }
        poise::Context::Application(app)
            if app.has_sent_initial_response.load(Ordering::SeqCst) =>
        {
            let builder = reply.to_slash_followup_response(followup());
            Ok(Sent::Posted(
                app.interaction.create_followup(http, builder).await?.id,
            ))
        }
        poise::Context::Application(app) => {
            let builder = reply.to_slash_initial_response(response());
            app.interaction
                .create_response(http, discord::CreateInteractionResponse::Message(builder))
                .await?;
            app.has_sent_initial_response.store(true, Ordering::SeqCst);
            Ok(Sent::Initial(app.interaction, http))
        }
    }
}
