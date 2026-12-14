use super::*;
use crate::config::remote_agents;
use crate::services::discord::settings::resolve_role_binding;
use adk_runtime::services::remote_agent_mailbox::{self, NewRequest};

pub(super) async fn consumes(
    ctx: &serenity::Context,
    data: &Data,
    message: &serenity::Message,
    thread_parent: Option<ChannelId>,
) -> Result<bool, Error> {
    let channel = message.channel_id;
    let pool = data.shared.pg_pool.as_ref();
    let Some(binding) = remote_agents::binding(channel.get()) else {
        return Ok(thread_parent
            .is_some_and(|parent| remote_agents::binding(parent.get()).is_some())
            || remote_agent_mailbox::historical_message(pool, channel.get(), message.id.get())
                .await?);
    };
    let Some(guild) = message.guild_id else {
        return Ok(true);
    };
    let bot = ctx.cache.current_user().id;
    let author = message.author.id.get();
    let text = message.content.trim();
    let settings = data.shared.settings.read().await.clone();
    if bot.get() != binding.ingress_bot_user_id
        || thread_parent.is_some()
        || message.author.bot
        || message.webhook_id.is_some()
        || message.message_reference.is_some()
        || !message.attachments.is_empty()
        || text.is_empty()
        || !health::turn_deliver::author_allowed_for_human_input(
            settings.owner_user_id,
            &settings.allowed_user_ids,
            author,
        )
        || !settings::bot_settings_allow_channel(&settings, channel, false)
        || should_skip_for_missing_required_mention(&settings, channel, false, text, bot)
        || turn_message_rejection(
            message,
            Some(bot.get()),
            data.shared.known_slash_commands.get(),
            TurnBotIds {
                allowed: &[],
                announce: None,
                notify: None,
            },
        )
        .is_some()
    {
        return Ok(true);
    }
    let serenity::Channel::Guild(verified) = channel
        .to_channel(&ctx.http)
        .await
        .map_err(|_| "remote mailbox channel verification unavailable")?
    else {
        return Ok(true);
    };
    if verified.id != channel
        || verified.guild_id != guild
        || verified.kind != serenity::ChannelType::Text
        || resolve_role_binding(channel, Some(&verified.name)).is_some()
    {
        return Ok(true);
    }
    let pool = pool.ok_or("remote mailbox storage unavailable")?;
    let config = remote_agents::current().ok_or("remote mailbox config unavailable")?;
    let peer = config
        .peers
        .get(&binding.peer)
        .ok_or("remote mailbox peer unavailable")?;
    let peer_identity = config
        .peer_identity(&binding.peer, peer)
        .ok_or("remote mailbox identity unavailable")?;
    remote_agent_mailbox::accept(
        pool,
        NewRequest {
            discord_message_id: message.id.get(),
            origin_guild_id: guild.get(),
            origin_channel_id: channel.get(),
            reply_bot_identity: &bot.get().to_string(),
            peer_identity: &peer_identity,
            mailbox_id: &peer.mailbox_id,
            text: &message.content,
            timeout_secs: 600,
        },
    )
    .await?;
    Ok(true)
}
