use crate::services::chat::outbound::bot_http;
use std::sync::Arc;

use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude::{
    self as serenity, AutoArchiveDuration, ChannelType, CreateThread, EditThread, Http,
};

use super::rest::build_serenity_http;
use super::transport::{SerenityOutboundClient, channel_unavailable};
use crate::domain::channel::{ChannelMessage, MarkedMessage, NoticeMark};
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::domain::outbound::OutboundDelivery;
use crate::services::chat::ids::{
    channel_id, message_id, sdk_channel, sdk_message, sdk_user, user_id,
};
use crate::services::chat::outbound::bot_http::RuntimeHttpCache;
use crate::services::chat::shared_state::{PortFuture, ThreadOpen};
use crate::services::chat::{SharedData, safety_refusal_card, settings, thread_api};

fn bot(cache: &RuntimeHttpCache) -> Result<Arc<Http>, String> {
    bot_http::bot(cache).ok_or_else(|| "no http".to_string())
}

pub fn outbound(
    shared: &SharedData,
    token_hash: Option<&str>,
) -> Option<Arc<dyn OutboundDelivery>> {
    let http = match token_hash {
        Some(hash) => {
            let token = settings::resolve_discord_token_by_hash(hash)?;
            Arc::new(build_serenity_http(&token))
        }
        None => bot_http::bot(&shared.http)?,
    };
    Some(Arc::new(SerenityOutboundClient::new(
        http,
        shared.api_timestamps.clone(),
    )))
}

pub async fn revise_post(
    http: Arc<Http>,
    channel: ChannelId,
    message_id: MessageId,
    content: &str,
) -> bool {
    use crate::domain::outbound::{DeliveryResult, OutboundOperationKey, intent::direct_intent};
    let intent = direct_intent(channel, content, false)
        .with_operation(OutboundOperationKey::Edit { message_id });
    matches!(
        SerenityOutboundClient::unpaced(http).deliver(intent).await,
        DeliveryResult::Sent { .. }
    )
}

pub async fn discard_post(http: Arc<Http>, channel: ChannelId, message_id: MessageId) -> bool {
    use crate::domain::outbound::{DeliveryResult, OutboundOperationKey, intent::direct_intent};
    let intent = direct_intent(channel, "", false)
        .with_operation(OutboundOperationKey::Delete { message_id });
    let client = SerenityOutboundClient::new(http, Arc::default());
    matches!(
        client.deliver(intent).await,
        DeliveryResult::Sent { .. } | DeliveryResult::ConfirmedMissing { .. }
    )
}

pub fn channel(
    cache: &RuntimeHttpCache,
    gateway_only: bool,
) -> Option<crate::services::chat::shared_state::TurnIo> {
    if gateway_only {
        bot_http::context(cache).map(|ctx| super::channel::turn_io(&ctx.http))
    } else {
        bot_http::bot(cache).as_ref().map(super::channel::turn_io)
    }
}

pub fn message(
    cache: &RuntimeHttpCache,
    (channel, message): (ChannelId, MessageId),
) -> PortFuture<'_, Result<ChannelMessage, String>> {
    Box::pin(async move {
        let http = bot(cache)?;
        let read = admitted(sdk_channel(channel).message(&http, sdk_message(message))).await;
        let read = read.map_err(|error| error.to_string())?;
        Ok(ChannelMessage {
            id: message_id(read.id),
            channel_id: channel_id(read.channel_id),
            guild_id: read.guild_id.map(|guild| guild.get()),
            author_id: user_id(read.author.id),
            author_is_bot: read.author.bot,
            content: read.content,
        })
    })
}

pub fn marked_message(
    cache: &RuntimeHttpCache,
    wanted: MarkedMessage,
) -> PortFuture<'_, Result<Option<MessageId>, (String, bool)>> {
    Box::pin(async move {
        let http = bot(cache).map_err(|error| (error, false))?;
        let found = find_marked(&http, &wanted).await;
        found.map_err(|error| (error.to_string(), channel_unavailable(&error)))
    })
}

async fn find_marked(
    http: &serenity::Http,
    wanted: &MarkedMessage,
) -> serenity::Result<Option<MessageId>> {
    let bot_id = admitted(http.get_current_user()).await?.id;
    let matches = |m: &serenity::Message| {
        if m.author.id != bot_id || channel_id(m.channel_id) != wanted.channel {
            return false;
        }
        match &wanted.mark {
            NoticeMark::Footer { texts, footer } => {
                texts.contains(&crate::services::chat::http::message_text(m))
                    && m.embeds
                        .iter()
                        .any(|e| e.footer.as_ref().is_some_and(|f| &f.text == footer))
            }
            NoticeMark::Setup { fragment, .. } => m.embeds.iter().any(|e| {
                e.url.as_deref().is_some_and(|u| {
                    u.starts_with("https://discord.com/channels/")
                        && u.rsplit_once('#')
                            .is_some_and(|(_, f)| f == fragment.as_str())
                })
            }),
        }
    };
    if let NoticeMark::Setup { id: Some(id), .. } = &wanted.mark {
        return match admitted(sdk_channel(wanted.channel).message(http, sdk_message(*id))).await {
            Ok(m) if message_id(m.id) == *id && matches(&m) => Ok(Some(*id)),
            Ok(_) => Err(serenity::Error::Other(
                "stored held notice did not match its marker",
            )),
            Err(error) if crate::services::chat::http::is_unknown_message(&error) => Ok(None),
            Err(error) => Err(error),
        };
    }
    let mut cursor = sdk_message(wanted.after);
    let mut found = None;
    loop {
        let page = serenity::GetMessages::new().after(cursor).limit(100);
        let messages = admitted(sdk_channel(wanted.channel).messages(http, page)).await?;
        for m in messages.iter().filter(|m| matches(m)) {
            if matches!(&wanted.mark, NoticeMark::Footer { .. }) {
                return Ok(Some(message_id(m.id)));
            }
            if found.replace(message_id(m.id)).is_some() {
                return Err(serenity::Error::Other("ambiguous setup notice identity"));
            }
        }
        if messages.len() < 100 {
            return Ok(found);
        }
        cursor = messages
            .iter()
            .map(|message| message.id)
            .max()
            .filter(|next| *next > cursor)
            .ok_or(serenity::Error::Other(
                "custody notice history cursor did not advance",
            ))?;
    }
}

pub fn user_name(cache: &RuntimeHttpCache, user: UserId) -> PortFuture<'_, Option<String>> {
    Box::pin(async move {
        let http = bot(cache).ok()?;
        let read = admitted(sdk_user(user).to_user(&http)).await;
        read.ok().map(|user| user.name)
    })
}

pub fn safety_refused(cache: &RuntimeHttpCache, channel: u64, key: &str) {
    safety_refusal_card::refused(channel, key, bot_http::bot(cache));
}

pub fn archive_threads(cache: &RuntimeHttpCache, source: ChannelId) {
    if let Some(http) = bot_http::bot(cache) {
        thread_api::archive_threads(http, source);
    }
}

pub fn safety_reset(channel: u64) -> Option<PortFuture<'static, ()>> {
    let retire = safety_refusal_card::reset(channel, None)?;
    Some(Box::pin(retire))
}

pub fn typing(cache: &RuntimeHttpCache, channel: ChannelId) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move {
        let http = bot(cache)?;
        super::rest::typing(&http, channel).await
    })
}

pub(crate) async fn create_thread(
    http: &Http,
    parent: ChannelId,
    name: String,
    open: ThreadOpen,
) -> anyhow::Result<ChannelId> {
    let (private, strict, archive) = match open {
        ThreadOpen::Session => (false, false, AutoArchiveDuration::OneWeek),
        ThreadOpen::Routine { private, strict } => (private, strict, AutoArchiveDuration::OneDay),
    };
    let parent = sdk_channel(parent);
    let kind = if private {
        ChannelType::PrivateThread
    } else {
        ChannelType::PublicThread
    };
    let builder = CreateThread::new(name.chars().take(100).collect::<String>())
        .kind(kind)
        .auto_archive_duration(archive);
    let thread = admitted(parent.create_thread(http, builder))
        .await
        .map_err(|error| {
            if strict || archive == AutoArchiveDuration::OneWeek {
                error.into()
            } else {
                anyhow::anyhow!("discord create thread in {}: {error}", parent.get())
            }
        })?;
    let verified = thread.parent_id == Some(parent) && thread.kind == kind && thread.id != parent;
    if !verified && (strict || private) {
        anyhow::bail!("input thread does not match its parent and requested type");
    }
    if verified {
        crate::services::channel_roles::config_projection::remember_thread_parent(
            channel_id(thread.id),
            channel_id(parent),
        );
    }
    Ok(channel_id(thread.id))
}

pub fn open_thread(
    cache: &RuntimeHttpCache,
    parent: ChannelId,
    name: String,
    open: ThreadOpen,
) -> PortFuture<'_, Result<ChannelId, (u16, String)>> {
    Box::pin(async move {
        let http = bot(cache).map_err(|error| (0, error))?;
        create_thread(&http, parent, name, open)
            .await
            .map_err(thread_error)
    })
}

pub(crate) fn thread_error(error: anyhow::Error) -> (u16, String) {
    let status = error
        .downcast_ref::<serenity::Error>()
        .and_then(crate::services::chat::decision_forums::status);
    (status.unwrap_or_default(), error.to_string())
}

pub fn close_thread(
    cache: &RuntimeHttpCache,
    thread: ChannelId,
) -> PortFuture<'_, Result<(), String>> {
    Box::pin(async move {
        let closed = EditThread::new().archived(true).locked(true);
        admitted(sdk_channel(thread).edit_thread(&bot(cache)?, closed))
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    })
}

pub use crate::services::chat::actions::control::{IdleClear, check_idle};
#[cfg(windows)]
pub use crate::services::chat::actions::control::{WINDOWS_RELAY, WindowsRelay};
