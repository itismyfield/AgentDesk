use crate::domain::ids::ChannelId;
use crate::services::chat::discord_a2ui::DiscordMessage;
use crate::services::chat::http::{dispatch_channel_card, dispatch_untrusted_channel_text};
use crate::services::chat::outbound::bot_http::{BotHandles, RuntimeHttpCache};
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::session_runtime::read_thread_parent;
use crate::services::chat::shared_state::ThreadOpen;
use crate::services::chat::thread_api;
use adk_engine::services::routines::discord_port::{
    OpenThread, RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
};
use anyhow::{Result, anyhow, bail};
use poise::serenity_prelude::{Error, Http, StatusCode};
use serde_json::json;
use std::sync::Arc;

pub async fn routine_bot(handles: &BotHandles, bot: &str) -> RoutineBotHttpResult {
    handles.resolve_bot_http(bot).await.map(routine_http_target)
}

pub fn routine_owner(
    cache: &RuntimeHttpCache,
) -> Option<crate::services::chat::status::routine_ports::RoutineOwner> {
    let http = super::outbound::bot_http::bot(cache)?;
    let owner: Arc<dyn Send + Sync> = cache.routine_identity.clone();
    Some(crate::services::chat::status::routine_ports::RoutineOwner {
        io: turn_io(&http),
        owner: owner.clone(),
        target: Box::new(move |open| input_target(http, owner, open)),
    })
}
pub fn routine_http_target(http: Arc<Http>) -> RoutineInputTarget {
    let open = http.clone();
    input_target(
        http.clone(),
        http,
        Box::new(move |parent, name, private, strict| {
            let http = open.clone();
            Box::pin(async move {
                let open = ThreadOpen::Routine { private, strict };
                super::outbound::ports::create_thread(&http, ChannelId::new(parent), name, open)
                    .await
                    .map(ChannelId::get)
                    .map_err(super::outbound::ports::thread_error)
            })
        }),
    )
}

fn input_target(
    http: Arc<Http>,
    owner: Arc<dyn Send + Sync>,
    open: Box<OpenThread>,
) -> RoutineInputTarget {
    let read = http.clone();
    let reopen = http.clone();
    let category = http.clone();
    let notice = http.clone();
    RoutineInputTarget::new(
        owner,
        open,
        move |thread| {
            let http = read.clone();
            Box::pin(async move {
                read_thread_parent(&turn_io(&http), ChannelId::new(thread))
                    .await
                    .map(|parent| parent.map(ChannelId::get))
                    .map_err(|error| (error.status.unwrap_or_default(), error.to_string()))
            })
        },
        move |thread, archived| {
            let http = reopen.clone();
            Box::pin(async move {
                thread_api::set_archived(&http, ChannelId::new(thread), archived, true).await
            })
        },
        move |channel| {
            let http = category.clone();
            Box::pin(async move {
                match crate::services::chat::outbound::channel::timed_channel_read(
                    &http,
                    ChannelId::new(channel),
                    "decision_target",
                )
                .await
                {
                    Ok(read) => Ok(read.guild().is_some_and(|by| by.parent_id.is_some())),
                    Err(Error::Http(gone)) if gone.status_code() == Some(StatusCode::NOT_FOUND) => {
                        Ok(false)
                    }
                    Err(error) => Err(error.into()),
                }
            })
        },
        move |channel, content| {
            let http = notice.clone();
            Box::pin(async move { post_routine_notice(&http, channel, content).await })
        },
    )
}

async fn post_routine_notice(http: &Http, channel: u64, content: RoutineNotice) -> Result<u64> {
    if channel == 0 {
        bail!("invalid routine notice channel");
    }
    let channel = ChannelId::new(channel);
    let message = match content {
        RoutineNotice::Card(card) => {
            return super::delegation_card::post_routine_card(http, channel.get(), card).await;
        }
        RoutineNotice::Text(text) => dispatch_untrusted_channel_text(http, channel, text).await,
        RoutineNotice::Detection(text) => {
            let card = DiscordMessage::container(
                vec![json!({"type":10,"content":text})],
                json!({"parse":[]}),
            );
            dispatch_channel_card(http, channel, &card).await
        }
    }
    .map_err(crate::services::chat::http::classify_discord_post_error)
    .map_err(|error| anyhow!("{error}"))?;
    Ok(message.id.get())
}
