use discord::http::{LightMethod, Request, Route};
use poise::serenity_prelude as discord;
use sqlx::PgPool;
use uuid::Uuid;

use super::action_handle::ActionHandle;
use crate::db::decisions::{
    discussion::{self, Selection, Thread},
    requests::{self, Publication, PublicationOutcome, PublicationState, RequestRow},
};
use crate::db::postgres::PooledAdvisoryLock;
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::{Error, SharedData, decision_forums, health::HealthRegistry};
use crate::services::provider::ProviderKind;

pub(super) const BUTTON: &str = "decision:";

fn can_start(request: &RequestRow, provider: &ProviderKind) -> Result<bool, Error> {
    Ok(super::super::health::decision_target::supports_start(
        request.logical_channel_id.parse()?,
        request.target_channel_id.parse()?,
        provider,
    ))
}

pub(crate) async fn publish(
    pool: &PgPool,
    registry: &HealthRegistry,
    id: Uuid,
    logical: u64,
    provider: &ProviderKind,
) -> Result<Publication, Error> {
    let request = requests::load(pool, id, None)
        .await?
        .ok_or("decision request unavailable")?;
    let channel = discord::ChannelId::new(logical);
    let shared = registry
        .shared_for_provider_on_channel(provider, channel)
        .await
        .ok_or("decision_bot_unavailable")?;
    let ctx = shared
        .http
        .cached_serenity_ctx
        .get()
        .ok_or("decision_bot_unavailable")?;
    if !shared
        .bot_connected
        .load(std::sync::atomic::Ordering::Acquire)
    {
        return Err("decision_bot_unavailable".into());
    }
    let owner = owner(&shared).await.ok_or("decision_owner_unavailable")?;
    let bot = ctx.cache.current_user().id.get();
    let app = ctx
        .http
        .application_id()
        .ok_or("decision_bot_unavailable")?
        .get();
    if request.publication.publication == PublicationState::Pending {
        let discord::Channel::Guild(scope) = channel.to_channel(&ctx.http).await? else {
            return Err("target_category_unavailable".into());
        };
        let category = scope.parent_id.ok_or("target_category_unavailable")?;
        let announce =
            super::super::health::resolve_utility_bot_http(registry, UtilityBotRole::Announce)
                .await
                .map_err(|(_, error)| error)?;
        let config = crate::config::snapshot()
            .map(|config| config.discord.decisions.clone())
            .unwrap_or_default();
        let forum = decision_forums::resolve_or_create(
            pool,
            &announce,
            &config,
            scope.guild_id,
            category,
            "decision",
            None,
        )
        .await?;
        super::ingress::remember(forum.id);
        let handles: Vec<_> = request
            .options
            .iter()
            .map(|_| ActionHandle::generate().to_namespaced_id(BUTTON))
            .collect();
        let status = if can_start(&request, provider)? {
            "게시 준비 중"
        } else {
            "세션 기동을 지원하지 않아 선택을 받을 수 없습니다."
        };
        if requests::begin_publication(pool, id, forum.id, bot, app, &handles).await? {
            let message = discord::CreateMessage::new()
                .content(content(&request, owner, status))
                .allowed_mentions(mentions(owner, true))
                .components(buttons(&request, &handles, true));
            let title: String = request.title.chars().take(100).collect();
            let post = discord::CreateForumPost::new(title, message);
            let outcome = discord::ChannelId::new(forum.id)
                .create_forum_post(&ctx.http, post)
                .await;
            match outcome {
                Ok(thread) => record(pool, id, thread.id).await?,
                Err(error)
                    if matches!(decision_forums::status(&error), Some(400 | 401 | 403 | 404)) =>
                {
                    let reason = if decision_forums::status(&error) == Some(403) {
                        "decision_post_forbidden"
                    } else {
                        "decision_post_rejected"
                    };
                    requests::settle_publication(pool, id, PublicationOutcome::Rejected(reason))
                        .await?;
                }
                Err(error) => {
                    tracing::warn!(%id, %error, "decision starter receipt is unknown");
                    return Ok(Publication {
                        publication: PublicationState::Posting,
                        forum_id: Some(forum.id.to_string()),
                        ..Publication::default()
                    });
                }
            }
        }
    }
    let lock = PooledAdvisoryLock::acquire(pool, "decision_publication", &id.to_string()).await?;
    let result = async {
        if let Some(thread) = discussion::publication(pool, id).await?
            && thread.provider_bot_id == bot.to_string()
            && thread.provider_application_id == app.to_string()
            && matches!(
                thread.state,
                PublicationState::Disabled | PublicationState::Activating
            )
        {
            project(pool, registry, ctx, &thread, &request, (owner, provider)).await?;
        }
        let saved = requests::load(pool, id, None)
            .await?
            .ok_or("decision request unavailable")?;
        Ok(saved.publication)
    }
    .await;
    lock.unlock().await?;
    result
}

pub(super) async fn owner(shared: &SharedData) -> Option<discord::UserId> {
    shared
        .settings
        .read()
        .await
        .owner_user_id
        .filter(|id| *id != 0)
        .map(discord::UserId::new)
}

async fn record(pool: &PgPool, id: Uuid, thread: discord::ChannelId) -> Result<(), sqlx::Error> {
    requests::settle_publication(
        pool,
        id,
        PublicationOutcome::Disabled {
            thread_id: thread.get(),
            message_id: thread.get(),
        },
    )
    .await?;
    Ok(())
}

pub(super) async fn reconcile(
    pool: &PgPool,
    ctx: &discord::Context,
    item: &Thread,
) -> Result<(), Error> {
    let forum: discord::ChannelId = item.forum_id.parse()?;
    let discord::Channel::Guild(channel) = forum.to_channel(&ctx.http).await? else {
        return Err("decision forum unavailable".into());
    };
    let active = ctx.http.get_guild_active_threads(channel.guild_id).await?;
    if adopt(pool, &ctx.http, item, forum, active.threads).await? {
        return Ok(());
    }
    let mut before: Option<discord::Timestamp> = None;
    loop {
        let mut params = vec![("limit", "100".to_owned())];
        if let Some(stamp) = before {
            params.push(("before", stamp.to_string()));
        }
        let path = Route::ChannelArchivedPublicThreads { channel_id: forum };
        let page: discord::ThreadsData = ctx
            .http
            .fire(Request::new(path, LightMethod::Get).params(Some(params)))
            .await?;
        let oldest = page
            .threads
            .iter()
            .filter_map(|thread| thread.thread_metadata?.archive_timestamp)
            .min();
        if adopt(pool, &ctx.http, item, forum, page.threads).await?
            || !page.has_more
            || oldest.is_none()
            || oldest == before
        {
            return Ok(());
        }
        before = oldest;
    }
}

async fn adopt(
    pool: &PgPool,
    http: &discord::Http,
    item: &Thread,
    forum: discord::ChannelId,
    threads: Vec<discord::GuildChannel>,
) -> Result<bool, Error> {
    for thread in threads {
        if thread.parent_id != Some(forum)
            || thread.owner_id.map(|id| id.to_string()).as_ref() != Some(&item.provider_bot_id)
        {
            continue;
        }
        let Ok(starter) = thread
            .id
            .message(http, discord::MessageId::new(thread.id.get()))
            .await
        else {
            continue;
        };
        if starter.author.id.to_string() == item.provider_bot_id
            && starter.content.ends_with(&marker(item.request_id))
            && starter
                .application_id
                .is_none_or(|app| app.to_string() == item.provider_application_id)
        {
            record(pool, item.request_id, thread.id).await?;
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn project(
    pool: &PgPool,
    registry: &HealthRegistry,
    ctx: &discord::Context,
    item: &Thread,
    request: &RequestRow,
    (owner, provider): (discord::UserId, &ProviderKind),
) -> Result<(), Error> {
    use PublicationState::{Activating, Closed, Disabled, Open, Selected};
    let mut from = item.state;
    if matches!(from, Disabled | Activating) && !can_start(request, provider)? {
        return Ok(());
    }
    if from == Disabled {
        discussion::rendered(pool, item.request_id, Disabled, Activating).await?;
        from = Activating;
    }
    let selection = discussion::selection(pool, item.request_id).await?;
    let (to, status) = match selection.as_ref() {
        None => (Open, "선택 대기 중".to_owned()),
        Some(Selection {
            option_ordinal,
            state,
        }) => {
            let label = format!("{option_ordinal}번");
            match state.as_str() {
                "delivered" => (Closed, format!("선택: {label} · 세션에 전달됨")),
                "failed" => (Closed, format!("선택: {label} · 세션에 전달하지 못함")),
                "unknown_closed" => (Closed, format!("선택: {label} · 전달 여부 확인 불가")),
                _ => (Selected, format!("선택: {label} · 세션 전달 대기 중")),
            }
        }
    };
    if from == to {
        return Ok(());
    }
    let channel: discord::ChannelId = item
        .forum_thread_id
        .as_deref()
        .ok_or("decision thread unavailable")?
        .parse()?;
    let message: discord::MessageId = item
        .forum_message_id
        .as_deref()
        .ok_or("decision starter unavailable")?
        .parse()?;
    let discord::Channel::Guild(current) = channel.to_channel(&ctx.http).await? else {
        return Err("decision thread unavailable".into());
    };
    if current.parent_id.map(|parent| parent.to_string()).as_ref() != Some(&item.forum_id) {
        return Err("decision thread moved".into());
    }
    if current
        .thread_metadata
        .is_some_and(|metadata| metadata.archived || metadata.locked)
    {
        let announce =
            super::super::health::resolve_utility_bot_http(registry, UtilityBotRole::Announce)
                .await
                .map_err(|(_, error)| error)?;
        channel
            .edit_thread(
                &announce,
                discord::EditThread::new().archived(false).locked(false),
            )
            .await?;
    }
    crate::services::discord::http::dispatch_channel_edit(
        &ctx.http,
        channel,
        message,
        discord::EditMessage::new()
            .content(content(request, owner, &status))
            .allowed_mentions(mentions(owner, false))
            .components(buttons(request, &item.button_handles, to != Open)),
    )
    .await?;
    if to == Closed {
        let announce =
            super::super::health::resolve_utility_bot_http(registry, UtilityBotRole::Announce)
                .await
                .map_err(|(_, error)| error)?;
        channel
            .edit_thread(
                &announce,
                discord::EditThread::new().archived(true).locked(true),
            )
            .await?;
    }
    discussion::rendered(pool, item.request_id, from, to).await?;
    Ok(())
}

fn marker(id: Uuid) -> String {
    format!("-# Decision {id}")
}

pub(super) fn recommendation(percent: Option<i16>) -> String {
    percent.map_or_else(|| "추천 확인 불가".into(), |n| format!("추천 {n}%"))
}

pub(super) fn content(request: &RequestRow, owner: discord::UserId, status: &str) -> String {
    use std::fmt::Write;
    let choices =
        request
            .options
            .iter()
            .enumerate()
            .fold(String::new(), |mut text, (i, option)| {
                let chance = recommendation(option.recommendation_percent);
                let _ = writeln!(
                    text,
                    "{}. {} ({chance}) {}",
                    i + 1,
                    option.label,
                    option.detail
                );
                text
            });
    format!(
        "<@{owner}> **{}**\n{}\n\n{choices}\n{} · ref={}\n{status}\n{}",
        request.title,
        request.context,
        request.agent_id,
        request.request_ref,
        marker(request.request_id)
    )
}

pub(super) fn mentions(owner: discord::UserId, ping: bool) -> discord::CreateAllowedMentions {
    let mentions = discord::CreateAllowedMentions::new();
    if ping {
        mentions.users([owner])
    } else {
        mentions
    }
}

fn buttons(
    request: &RequestRow,
    handles: &[String],
    disabled: bool,
) -> Vec<discord::CreateActionRow> {
    vec![discord::CreateActionRow::Buttons(
        request
            .options
            .iter()
            .zip(handles)
            .enumerate()
            .map(|(index, (option, id))| {
                discord::CreateButton::new(id)
                    .label(
                        format!("{}. {}", index + 1, option.label)
                            .chars()
                            .take(80)
                            .collect::<String>(),
                    )
                    .disabled(disabled)
            })
            .collect(),
    )]
}
