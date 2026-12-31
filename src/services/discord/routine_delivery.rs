use crate::domain::ids::ChannelId;
use crate::services::chat::a2ui::DiscordMessage;
use crate::services::chat::http::{dispatch_channel_card, dispatch_untrusted_channel_text};
use crate::services::chat::outbound::bot_http::{BotHandles, RuntimeHttpCache};
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::session_runtime::read_thread_parent;
use crate::services::chat::{ids, thread_api};
use adk_engine::services::routines::discord_port::{
    RoutineBotHttpResult, RoutineInputTarget, RoutineNotice,
};
use anyhow::{Result, anyhow, bail};
use poise::serenity_prelude::{
    AutoArchiveDuration, ChannelType, CreateThread, Error, Http, StatusCode,
};
use serde_json::json;
use std::sync::Arc;

impl BotHandles {
    pub async fn routine_bot(&self, bot: &str) -> RoutineBotHttpResult {
        self.resolve_bot_http(bot).await.map(routine_http_target)
    }
}

pub fn routine_owner(
    cache: &RuntimeHttpCache,
) -> Option<crate::services::chat::status::routine_ports::RoutineOwner> {
    let http = super::outbound::bot_http::bot(cache)?;
    let owner: Arc<dyn Send + Sync> = cache.routine_identity.clone();
    Some(crate::services::chat::status::routine_ports::RoutineOwner {
        io: turn_io(&http),
        owner: owner.clone(),
        target: Box::new(move || input_target(http, owner)),
    })
}
pub fn routine_http_target(http: Arc<Http>) -> RoutineInputTarget {
    input_target(http.clone(), http)
}

fn input_target(http: Arc<Http>, owner: Arc<dyn Send + Sync>) -> RoutineInputTarget {
    let open = http.clone();
    let read = http.clone();
    let reopen = http.clone();
    let category = http.clone();
    let notice = http.clone();
    let mut target = RoutineInputTarget::new(
        owner,
        move |parent, name, private, strict| {
            let http = open.clone();
            Box::pin(async move {
                let parent = ids::sdk_channel(ChannelId::new(parent));
                let kind = if private {
                    ChannelType::PrivateThread
                } else {
                    ChannelType::PublicThread
                };
                let builder = CreateThread::new(name.chars().take(100).collect::<String>())
                    .kind(kind)
                    .auto_archive_duration(AutoArchiveDuration::OneDay);
                let thread = adk_runtime::services::discord_http::admitted(
                    parent.create_thread(&*http, builder),
                )
                .await
                .map_err(|error| {
                    if strict {
                        error.into()
                    } else {
                        anyhow!("discord create thread in {}: {error}", parent.get())
                    }
                })?;
                let verified =
                    thread.parent_id == Some(parent) && thread.kind == kind && thread.id != parent;
                if !verified && strict {
                    bail!("input thread does not match its parent and requested type");
                }
                if verified {
                    crate::services::channel_roles::config_projection::remember_thread_parent(
                        ids::channel_id(thread.id),
                        ids::channel_id(parent),
                    );
                }
                Ok(thread.id.get())
            })
        },
        move |thread| {
            let http = read.clone();
            Box::pin(async move {
                read_thread_parent(&turn_io(&http), ChannelId::new(thread))
                    .await
                    .map(|parent| parent.map(ChannelId::get))
                    .map_err(|error| (error.status.unwrap_or_default(), error.to_string()))
            })
        },
        move |thread| {
            let http = reopen.clone();
            Box::pin(
                async move { thread_api::reopen_thread(&http, ChannelId::new(thread), true).await },
            )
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
    );
    target.archive = Some(Box::new(move |thread| {
        let http = http.clone();
        Box::pin(async move {
            let thread = ids::sdk_channel(ChannelId::new(thread));
            let edit = poise::serenity_prelude::EditThread::new()
                .archived(true)
                .locked(true);
            adk_runtime::services::discord_http::admitted(thread.edit_thread(&*http, edit)).await?;
            Ok(true)
        })
    }));
    target
}

async fn post_routine_notice(http: &Http, channel: u64, content: RoutineNotice) -> Result<u64> {
    if channel == 0 {
        bail!("invalid routine notice channel");
    }
    let channel = ChannelId::new(channel);
    let message = match content {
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
