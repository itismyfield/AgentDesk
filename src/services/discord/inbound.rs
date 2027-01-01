use crate::domain::ids::{ChannelId, MessageId};
use crate::logging::intake_stage::Span;
use crate::services::chat::http::{message_text, visible_text};
use crate::services::chat::ids;
use crate::services::chat::outbound::bot_http::{self, RuntimeHttpCache};
use crate::services::chat::prompt::reply_context::{AttachmentReplyItem, format_reply_context};
use crate::services::chat::shared_state::{Inbound, PortFuture};
use crate::services::chat::turn_admission::TurnMessage;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use poise::serenity_prelude::http::{LightMethod, Request, Route};
use std::{sync::Arc, time::Duration};

pub const INBOUND: Inbound = Inbound {
    turn_message,
    forwarded: forwarded_message,
    reply_context: |http, channel, message| Box::pin(build_reply_context(http, channel, message)),
    thread_starter,
};

pub fn turn_message(message: &serenity::Message) -> TurnMessage<'_> {
    use serenity::model::channel::MessageType::{InlineReply, Regular};
    let reply = message.referenced_message.as_ref().map(|m| &m.author);
    TurnMessage {
        channel: ids::channel_id(message.channel_id),
        message: ids::message_id(message.id),
        author: ids::user_id(message.author.id),
        author_is_bot: message.author.bot,
        ordinary_or_reply: matches!(message.kind, Regular | InlineReply),
        interaction_response: message.interaction_metadata.is_some(),
        human_origin: ids::prompt_origin(message).verified_human(),
        forwarded: ids::is_forwarded(message),
        has_attachments: !message.attachments.is_empty(),
        content: &message.content,
        people: message
            .mentions
            .iter()
            .chain(reply)
            .map(|user| (user.id.get(), user.bot))
            .collect(),
    }
}

pub fn forwarded_message(message: &serenity::Message) -> Option<Box<serenity::Message>> {
    if !ids::is_forwarded(message) {
        return None;
    }
    let mut input = Box::new(message.clone());
    if !input.content.trim().is_empty() {
        input.content.push_str("\n\n");
    }
    input.content.push_str("[전달한 글]");
    let mut readable = false;
    for snapshot in &mut input.message_snapshots {
        let text = visible_text(&snapshot.content, &snapshot.embeds).trim();
        readable |= !text.is_empty() || !snapshot.attachments.is_empty();
        for line in text.lines() {
            input.content.push_str("\n> ");
            input.content.push_str(line);
        }
        input.attachments.append(&mut snapshot.attachments);
    }
    if !readable {
        input.content.push_str(
            " Discord가 본문이나 첨부를 제공하지 않아 읽을 수 없다고 한 줄로 알려 주세요.",
        );
    }
    Some(input)
}

pub async fn build_reply_context(
    http: &serenity::Http,
    channel_id: ChannelId,
    new_message: &serenity::Message,
) -> Option<String> {
    new_message.message_reference.as_ref()?;
    let ref_msg = new_message.referenced_message.as_ref()?;
    let history = Span::start(new_message.id.get(), "reply_history_http");
    let page = serenity::builder::GetMessages::new()
        .before(ref_msg.id)
        .limit(4);
    let preceding = admitted(ids::sdk_channel(channel_id).messages(http, page)).await;
    history.finish(if preceding.is_ok() {
        "read"
    } else {
        "unavailable"
    });
    let preceding = preceding.unwrap_or_default();
    let preceding = preceding
        .iter()
        .map(|m| (m.author.name.as_str(), message_text(m)))
        .collect::<Vec<_>>();
    message_context(ref_msg, &preceding)
}

pub fn thread_starter(
    cache: &RuntimeHttpCache,
    (parent, thread, message): (ChannelId, ChannelId, MessageId),
) -> PortFuture<'_, Option<String>> {
    Box::pin(async move {
        let http = bot_http::bot(cache)?;
        let messages = bot_http::context(cache).map(|ctx| &ctx.cache);
        thread_starter_context(&http, messages, parent, thread, message).await
    })
}

pub async fn thread_starter_context(
    http: &serenity::Http,
    cache: Option<&Arc<serenity::Cache>>,
    parent: ChannelId,
    thread: ChannelId,
    user_message: MessageId,
) -> Option<String> {
    let starter = MessageId::new(thread.get());
    if user_message == starter {
        return None;
    }
    let quote = |message: &serenity::Message| {
        if message.kind == serenity::MessageType::ThreadCreated {
            return None;
        }
        message_context(message, &[])
    };
    if let Some(message) =
        cache.and_then(|cache| cache.message(ids::sdk_channel(parent), ids::sdk_message(starter)))
    {
        return quote(&message);
    }
    let read = Span::start(user_message.get(), "thread_starter_http");
    let route = Route::ChannelMessage {
        channel_id: ids::sdk_channel(parent),
        message_id: ids::sdk_message(starter),
    };
    let request = Request::new(route, LightMethod::Get);
    let lookup = admitted(http.fire::<serenity::MessageCreateEvent>(request));
    let result = tokio::time::timeout(Duration::from_secs(2), lookup).await;
    read.finish(match &result {
        Ok(Ok(_)) => "read",
        Ok(Err(_)) => "unavailable",
        Err(_) => "timeout",
    });
    let mut event = result.ok()?.ok()?;
    if let Some(cache) = cache {
        cache.update(&mut event);
    }
    quote(&event.message)
}

fn message_context(
    message: &serenity::Message,
    preceding_newest_first: &[(&str, &str)],
) -> Option<String> {
    let attachments = message
        .attachments
        .iter()
        .map(|file| AttachmentReplyItem {
            filename: file.filename.clone(),
            size: file.size,
            description: file.description.clone(),
        })
        .collect::<Vec<_>>();
    format_reply_context(
        &message.author.name,
        message.id.get(),
        message_text(message),
        &attachments,
        preceding_newest_first,
    )
}
