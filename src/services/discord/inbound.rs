use crate::domain::ids::{ChannelId, MessageId};
use crate::logging::intake_stage::Span;
use crate::services::chat::MessageReader;
use crate::services::chat::http::{MISSING_ORIGINAL, human_original, message_text, visible_text};
use crate::services::chat::ids;
use crate::services::chat::input::start::attachments::AttachmentDescriptor;
use crate::services::chat::outbound::bot_http::{self, RuntimeHttpCache};
use crate::services::chat::prompt::reply_context::{AttachmentReplyItem, format_reply_context};
use crate::services::chat::shared_state::{OriginalInput, PortFuture, ReceivedMessage};
use crate::services::chat::turn_admission::TurnMessage;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use poise::serenity_prelude::http::{LightMethod, Request, Route};
use std::{borrow::Cow, sync::Arc, time::Duration};

pub const READER: MessageReader = MessageReader {
    receive,
    reply_context: |http, channel, message| Box::pin(build_reply_context(http, channel, message)),
};

pub fn is_forwarded(message: &serenity::Message) -> bool {
    !message.message_snapshots.is_empty()
        || message
            .message_reference
            .as_ref()
            .is_some_and(|reference| reference.kind == serenity::MessageReferenceKind::Forward)
}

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
        forwarded: is_forwarded(message),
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

pub fn receive(message: &serenity::Message) -> ReceivedMessage<'_> {
    let mut received = ReceivedMessage {
        turn: turn_message(message),
        text: Cow::Borrowed(&message.content),
        attachments: describe(&message.attachments).collect(),
    };
    if !received.turn.forwarded {
        return received;
    }
    let text = received.text.to_mut();
    if !text.trim().is_empty() {
        text.push_str("\n\n");
    }
    text.push_str("[전달한 글]");
    let mut readable = false;
    for snapshot in &message.message_snapshots {
        let quoted = visible_text(&snapshot.content, &snapshot.embeds).trim();
        readable |= !quoted.is_empty() || !snapshot.attachments.is_empty();
        for line in quoted.lines() {
            text.push_str("\n> ");
            text.push_str(line);
        }
        received.attachments.extend(describe(&snapshot.attachments));
    }
    if !readable {
        text.push_str(
            " Discord가 본문이나 첨부를 제공하지 않아 읽을 수 없다고 한 줄로 알려 주세요.",
        );
    }
    received
}

fn describe(files: &[serenity::Attachment]) -> impl Iterator<Item = AttachmentDescriptor> + '_ {
    files.iter().map(|file| AttachmentDescriptor {
        filename: file.filename.clone(),
        url: file.url.clone(),
    })
}

pub async fn original_input(http: &serenity::Http, message: &serenity::Message) -> OriginalInput {
    let received = receive(message);
    OriginalInput {
        quote: build_reply_context(http, received.turn.channel, message).await,
        author: received.turn.author,
        text: received.text.into_owned(),
        attachments: received.attachments,
    }
}

pub fn original(
    cache: &RuntimeHttpCache,
    (channel, message): (ChannelId, MessageId),
) -> PortFuture<'_, Result<OriginalInput, &'static str>> {
    Box::pin(async move {
        let http = bot_http::bot(cache).ok_or(MISSING_ORIGINAL)?;
        let message = human_original(&http, channel, message.get()).await?;
        Ok(original_input(&http, &message).await)
    })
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
