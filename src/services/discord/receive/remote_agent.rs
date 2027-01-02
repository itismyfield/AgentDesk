use super::*;
use crate::config::remote_agents;
use crate::services::chat::settings::direct_role_binding;
use adk_runtime::services::remote_agent_mailbox::{self, NewRequest};

pub async fn consumes(
    ctx: &serenity::Context,
    data: &Data,
    message: &serenity::Message,
    observation: &session_runtime::IntakeChannelObservation,
) -> Result<bool, Error> {
    let channel = ids::channel_id(message.channel_id);
    let effective = observation.effective_channel_id();
    let Some(binding) = remote_agents::binding(channel.get()) else {
        return Ok(channel != effective && remote_agents::binding(effective.get()).is_some());
    };
    let Some(guild) = message.guild_id else {
        return Ok(true);
    };
    let bot = ctx.cache.current_user().id;
    let author = message.author.id.get();
    let text = message.content.trim();
    if bot.get() != binding.ingress_bot_user_id
        || binding
            .external_call_log
            .as_ref()
            .is_some_and(|log| log.reply_bot_user_id == author)
        || channel != effective
        || crate::services::chat::ids::candidate_message_id(message).is_none()
        || !message.attachments.is_empty()
        || text.is_empty()
    {
        return Ok(true);
    }
    let roles = gate::LiveBotRoles::resolve(&data.shared).await;
    let settings = data.shared.settings.read().await.clone();
    let bot_ids = roles.with_allowed(&settings.allowed_bot_ids);
    let known = bot_ids.is_known_sender(author);
    if (binding.personal()
        && (known
            || message.author.bot
            || message.author.system
            || !binding.admits_writer(author, settings.owner_user_id)))
        || bot_ids.notify == Some(author)
        || (!known && (message.author.bot || !settings.allows_human_input(author)))
        || (known && !should_admit_turn_message(bot_ids, &turn_message(message)))
        || !settings::bot_settings_allow_channel(&settings, channel)
        || should_skip_for_missing_required_mention(&settings, channel, text, bot)
        || turn_message_rejection(
            &turn_message(message),
            Some(bot.get()),
            data.shared.known_slash_commands.get(),
            bot_ids,
        )
        .is_some()
    {
        return Ok(true);
    }
    let result: Result<bool, Error> = async {
        let registry = data
            .shared
            .health_registry()
            .ok_or("remote mailbox bot registry unavailable")?;
        let clients = crate::services::chat::outbound::bot_http::clients(&registry);
        let Some(reply_bot_identity) = clients
            .reply_bot_identity(binding.reply_bot.as_deref())
            .await?
            .filter(|&id| id != author)
        else {
            return Ok(true);
        };
        observation
            .read_completed()
            .map_err(|_| "remote mailbox channel verification unavailable")?;
        let serenity::Channel::Guild(verified) =
            crate::services::chat::outbound::channel::timed_channel_read(
                &ctx.http,
                channel,
                "remote_mailbox_channel",
            )
            .await?
        else {
            return Ok(true);
        };
        if ids::channel_id(verified.id) != channel
            || verified.guild_id != guild
            || verified.kind != serenity::ChannelType::Text
            || direct_role_binding(channel, Some(&verified.name)).is_some()
        {
            return Ok(true);
        }
        let pool = data.shared.pg_pool.as_ref();
        let accepted = remote_agent_mailbox::accept(
            pool.ok_or("remote mailbox storage unavailable")?,
            NewRequest {
                human_author: !known
                    && !message.author.bot
                    && !message.author.system
                    && message.webhook_id.is_none(),
                discord_message_id: message.id.get(),
                origin_guild_id: guild.get(),
                origin_channel_id: channel.get(),
                reply_bot_identity,
                display_name: remote_agents::is_pull(&binding.service)
                    .then(|| clients.reply_bot_display_name(binding.reply_bot.as_deref()))
                    .flatten(),
                service: &binding.service,
                grok_agent: binding.grok_agent.as_deref(),
                mailbox: remote_agents::mailbox().ok_or("remote mailbox unavailable")?,
                text: &message.content,
                timeout_secs: remote_agents::request_timeout_secs(
                    &binding.service,
                    binding.personal(),
                ),
            },
        )
        .await;
        if accepted == Err(remote_agent_mailbox::Error::Secret) {
            if http::send_notice(
                &ctx.http,
                channel,
                "비밀값이 있어 보내지 않았어요.",
                "전송 중단",
                None,
            )
            .await
            .is_err()
            {
                tracing::warn!(
                    message_id = message.id.get(),
                    "remote mailbox refusal notice failed"
                );
            }
        } else {
            accepted?;
        }
        Ok(true)
    }
    .await;
    let notice = "접수 여부를 확인하지 못했어요. 잠시 뒤 다시 보내 주세요.";
    if result.is_err()
        && http::send_notice(&ctx.http, channel, notice, UNCONFIRMED_TITLE, Some(message))
            .await
            .is_err()
    {
        tracing::warn!(
            message_id = message.id.get(),
            "remote mailbox acceptance notice failed"
        );
    }
    result
}
