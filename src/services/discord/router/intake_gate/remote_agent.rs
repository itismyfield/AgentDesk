use super::*;
use crate::config::remote_agents;
use crate::services::discord::settings::direct_role_binding;
use adk_runtime::services::remote_agent_mailbox::{self, NewRequest};

pub(super) async fn consumes(
    ctx: &serenity::Context,
    data: &Data,
    message: &serenity::Message,
    thread_parent: Option<ChannelId>,
) -> Result<bool, Error> {
    let channel = message.channel_id;
    let pool = data.shared.pg_pool.as_ref();
    let candidate = remote_agent_mailbox::candidate_message_id(message).is_some();
    let Some(binding) = remote_agents::binding(channel.get()) else {
        return Ok(thread_parent
            .is_some_and(|parent| remote_agents::binding(parent.get()).is_some())
            || candidate
                && remote_agent_mailbox::historical_message(pool, message.id.get()).await?);
    };
    let Some(guild) = message.guild_id else {
        return Ok(true);
    };
    let bot = ctx.cache.current_user().id;
    let author = message.author.id.get();
    let text = message.content.trim();
    if bot.get() != binding.ingress_bot_user_id
        || thread_parent.is_some()
        || !candidate
        || !message.attachments.is_empty()
        || text.is_empty()
    {
        return Ok(true);
    }
    let registry =
        health::registry_for(&data.shared).ok_or("remote mailbox bot registry unavailable")?;
    let Some(reply_bot_identity) = registry
        .reply_bot_identity(binding.reply_bot.as_deref())
        .await?
    else {
        return Ok(true);
    };
    if author == reply_bot_identity {
        return Ok(true);
    }
    let roles = gate::LiveBotRoles::resolve(&data.shared).await;
    let settings = data.shared.settings.read().await.clone();
    let bot_ids = roles.with_allowed(&settings.allowed_bot_ids);
    let known = bot_ids.is_known_sender(author);
    if bot_ids.notify == Some(author)
        || (!known && (message.author.bot || !settings.allows_human_input(author)))
        || (known && !should_admit_turn_message(bot_ids, message))
        || !settings::bot_settings_allow_channel(&settings, channel)
        || should_skip_for_missing_required_mention(&settings, channel, text, bot)
        || turn_message_rejection(
            message,
            Some(bot.get()),
            data.shared.known_slash_commands.get(),
            bot_ids,
        )
        .is_some()
    {
        return Ok(true);
    }
    let serenity::Channel::Guild(verified) =
        session_runtime::timed_channel_read(&ctx.http, channel, "remote_mailbox_channel")
            .await
            .map_err(|_| "remote mailbox channel verification unavailable")?
    else {
        return Ok(true);
    };
    if verified.id != channel
        || verified.guild_id != guild
        || verified.kind != serenity::ChannelType::Text
        || direct_role_binding(channel, Some(&verified.name)).is_some()
    {
        return Ok(true);
    }
    let pool = pool.ok_or("remote mailbox storage unavailable")?;
    let mailbox = remote_agents::mailbox().ok_or("remote mailbox unavailable")?;
    if let Err(error) = remote_agent_mailbox::accept(
        pool,
        NewRequest {
            discord_message_id: message.id.get(),
            origin_guild_id: guild.get(),
            origin_channel_id: channel.get(),
            reply_bot_identity,
            service: &binding.service,
            mailbox,
            text: &message.content,
            timeout_secs: 600,
        },
    )
    .await
    {
        let notice = "접수를 확인하지 못했어요. 잠시 뒤 다시 보내 주세요.";
        if http::send_channel_message_reply(&ctx.http, message, notice)
            .await
            .is_err()
        {
            tracing::warn!(
                message_id = message.id.get(),
                "remote mailbox acceptance notice failed"
            );
        }
        return Err(error.into());
    }
    Ok(true)
}
