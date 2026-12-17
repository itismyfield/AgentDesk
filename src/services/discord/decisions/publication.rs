use std::sync::Arc;

use discord::http::{LightMethod, Request, Route};
use poise::serenity_prelude as discord;
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, Lifecycle, PublicationOutcome, RequestRow};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::{Error, SharedData, decision_forums, health::HealthRegistry};

pub(super) const BUTTON: &str = "decision:";
const FORUM_NAME: &str = "decision";
const ASKED_LIMIT: usize = 1_400;

pub(super) async fn owner(shared: &SharedData) -> Option<discord::UserId> {
    let id = shared.settings.read().await.owner_user_id;
    id.filter(|id| *id != 0).map(discord::UserId::new)
}

async fn announce(registry: &HealthRegistry) -> Result<Arc<discord::Http>, Error> {
    super::super::health::resolve_utility_bot_http(registry, UtilityBotRole::Announce)
        .await
        .map_err(|(_, error)| error.into())
}

pub(super) async fn publish(
    pool: &PgPool,
    registry: &HealthRegistry,
    ctx: &discord::Context,
    request: &RequestRow,
    owner: discord::UserId,
) -> Result<(), Error> {
    let id = request.request_id;
    let app = ctx
        .http
        .application_id()
        .ok_or("decision bot unavailable")?;
    let logical: discord::ChannelId = request.logical_channel_id.parse()?;
    let discord::Channel::Guild(scope) = logical.to_channel(&ctx.http).await? else {
        return Err("decision target category unavailable".into());
    };
    let category = scope
        .parent_id
        .ok_or("decision target category unavailable")?;
    let config = crate::config::snapshot()
        .map(|config| config.discord.decisions.clone())
        .unwrap_or_default();
    let forum = decision_forums::resolve_or_create(
        pool,
        &*announce(registry).await?,
        &config,
        scope.guild_id,
        category,
        FORUM_NAME,
        None,
    )
    .await?;
    super::ingress::remember(forum.id);
    let handles: Vec<String> = (request.options.iter())
        .map(|_| format!("{BUTTON}{}", Uuid::new_v4().simple()))
        .collect();
    let bot = ctx.cache.current_user().id.get();
    if !requests::begin_publication(pool, id, forum.id, bot, app.get(), &handles).await? {
        return Ok(());
    }
    let message = discord::CreateMessage::new()
        .content(content(request, owner, "게시 준비 중"))
        .allowed_mentions(discord::CreateAllowedMentions::new().users([owner]))
        .components(buttons(request, &handles, true));
    let title: String = request.title.chars().take(100).collect();
    let posted = discord::ChannelId::new(forum.id)
        .create_forum_post(&ctx.http, discord::CreateForumPost::new(title, message))
        .await;
    let outcome = match posted {
        Ok(thread) => receipt(thread.id),
        Err(error) => match decision_forums::status(&error) {
            Some(403) => PublicationOutcome::Rejected("decision_post_forbidden"),
            Some(400 | 401 | 404) => PublicationOutcome::Rejected("decision_post_rejected"),
            _ => {
                tracing::warn!(%id, %error, "decision starter receipt is unknown");
                return Ok(());
            }
        },
    };
    requests::settle_publication(pool, id, outcome).await?;
    Ok(())
}

fn receipt(thread: discord::ChannelId) -> PublicationOutcome<'static> {
    PublicationOutcome::Disabled {
        thread_id: thread.get(),
        message_id: thread.get(),
    }
}

pub(super) async fn reconcile(
    pool: &PgPool,
    http: &discord::Http,
    request: &RequestRow,
) -> Result<(), Error> {
    let forum: discord::ChannelId = parsed(&request.publication.forum_id)?;
    let discord::Channel::Guild(channel) = forum.to_channel(http).await? else {
        return Err("decision forum unavailable".into());
    };
    let mut threads = http
        .get_guild_active_threads(channel.guild_id)
        .await?
        .threads;
    let archived = Route::ChannelArchivedPublicThreads { channel_id: forum };
    let archived =
        Request::new(archived, LightMethod::Get).params(Some(vec![("limit", "100".into())]));
    threads.extend(http.fire::<discord::ThreadsData>(archived).await?.threads);
    for thread in threads {
        let author = thread.owner_id.map(|id| id.to_string());
        if thread.parent_id != Some(forum) || author != request.provider_bot_id {
            continue;
        }
        let Ok(starter) = thread.id.message(http, thread.id.get()).await else {
            continue;
        };
        if starter.content.ends_with(&marker(request.request_id)) {
            requests::settle_publication(pool, request.request_id, receipt(thread.id)).await?;
            return Ok(());
        }
    }
    discussion::scanned(pool, request.request_id, None).await?;
    Ok(())
}

pub(super) fn parsed<T: std::str::FromStr>(id: &Option<String>) -> Result<T, Error> {
    let id = id.as_deref().and_then(|id| id.parse().ok());
    id.ok_or_else(|| "decision publication id unavailable".into())
}

pub(super) async fn open_thread(
    registry: &HealthRegistry,
    http: &discord::Http,
    request: &RequestRow,
) -> Result<discord::ChannelId, Error> {
    let thread: discord::ChannelId = parsed(&request.publication.forum_thread_id)?;
    let discord::Channel::Guild(current) = thread.to_channel(http).await? else {
        return Err("decision thread unavailable".into());
    };
    if current.parent_id.map(|id| id.to_string()) != request.publication.forum_id {
        return Err("decision thread moved".into());
    }
    if (current.thread_metadata).is_some_and(|thread| thread.archived || thread.locked) {
        let open = discord::EditThread::new().archived(false).locked(false);
        thread
            .edit_thread(&*announce(registry).await?, open)
            .await?;
    }
    Ok(thread)
}

pub(super) async fn project(
    pool: &PgPool,
    registry: &HealthRegistry,
    http: &discord::Http,
    request: &RequestRow,
    owner: discord::UserId,
) -> Result<(), Error> {
    let closed = request.lifecycle == Lifecycle::Closed;
    if !request.moderation_due || (closed && request.moderated_at.is_some()) {
        return Ok(());
    }
    let projected = render(pool, registry, http, request, owner).await;
    let projected = match projected {
        Ok(thread) if closed => {
            let end = discord::EditThread::new().archived(true).locked(true);
            match announce(registry).await {
                Ok(announce) => (thread.edit_thread(&*announce, end).await)
                    .map(drop)
                    .map_err(Error::from),
                Err(error) => Err(error),
            }
        }
        projected => projected.map(drop),
    };
    let error = projected.as_ref().err();
    let refused = (error.and_then(|error| error.downcast_ref::<discord::Error>()))
        .is_some_and(|error| matches!(decision_forums::status(error), Some(403 | 404)));
    if closed || error.is_some() {
        let error = error.map(|error| error.to_string());
        discussion::moderated(pool, request.request_id, error.as_deref(), refused).await?;
    }
    projected
}

async fn render(
    pool: &PgPool,
    registry: &HealthRegistry,
    http: &discord::Http,
    request: &RequestRow,
    owner: discord::UserId,
) -> Result<discord::ChannelId, Error> {
    let text = content(request, owner, &status(request));
    if request.rendered.as_deref() == Some(text.as_str()) {
        return parsed(&request.publication.forum_thread_id);
    }
    let thread = open_thread(registry, http, request).await?;
    let disabled = request.lifecycle != Lifecycle::Open;
    let edit = discord::EditMessage::new()
        .content(&text)
        .allowed_mentions(discord::CreateAllowedMentions::new())
        .components(buttons(request, &request.button_handles, disabled));
    let starter = parsed(&request.publication.forum_message_id)?;
    crate::services::discord::http::dispatch_channel_edit(http, thread, starter, edit).await?;
    discussion::rendered(pool, request.request_id, &text).await?;
    Ok(thread)
}

fn status(request: &RequestRow) -> String {
    let chosen = (request.selected_option.zip(request.selected_at)).map(|(ordinal, at)| {
        let label = (request.options.get(ordinal as usize - 1)).map_or("", |o| o.label.as_str());
        let delivery = match request.delivery.as_deref() {
            Some("delivered") => "세션에 전달됨",
            Some("failed" | "closing") => "세션에 전달하지 못함",
            Some("unknown_closed") => "전달 여부 확인 불가",
            _ => "세션 전달 대기 중",
        };
        format!(
            "선택: {ordinal}. {label} · <t:{}:f> · {delivery}",
            at.timestamp()
        )
    });
    let ended = (request.closed_at).map(|at| format!("요청자가 종료함 · <t:{}:f>", at.timestamp()));
    let lines: Vec<String> = chosen.into_iter().chain(ended).collect();
    match lines.is_empty() {
        true => "선택 대기 중".into(),
        false => lines.join("\n"),
    }
}

fn marker(id: Uuid) -> String {
    format!("-# Decision {id}")
}

pub(super) fn recommendation(percent: Option<i16>) -> String {
    percent.map_or_else(|| "추천 확인 불가".into(), |n| format!("추천 {n}%"))
}

fn content(request: &RequestRow, owner: discord::UserId, status: &str) -> String {
    let choices: Vec<_> = (request.options.iter().enumerate())
        .map(|(index, option)| {
            let chance = recommendation(option.recommendation_percent);
            let detail = match option.detail.trim() {
                "" => String::new(),
                detail => format!(" — {detail}"),
            };
            format!("{}. {} ({chance}){detail}", index + 1, option.label)
        })
        .collect();
    format!(
        "<@{owner}> **{}**\n{}\n\n{}\n\n{} · ref={}\n{status}\n{}",
        request.title,
        request.context,
        choices.join("\n"),
        request.agent_id,
        request.request_ref,
        marker(request.request_id)
    )
}

pub(super) fn fits(ask: &super::Ask) -> bool {
    let options = ask.options.iter().flat_map(|o| [&o.label, &o.detail]);
    let text = [&ask.title, &ask.context, &ask.agent_id, &ask.request_ref];
    let units = |text: &String| text.encode_utf16().count();
    options.chain(text).map(units).sum::<usize>() <= ASKED_LIMIT
}

fn buttons(request: &RequestRow, ids: &[String], disabled: bool) -> Vec<discord::CreateActionRow> {
    let button = |(index, id): (usize, &String)| {
        let label = format!("{}. {}", index + 1, request.options[index].label);
        discord::CreateButton::new(id)
            .label(label.chars().take(80).collect::<String>())
            .disabled(disabled)
    };
    let row = ids
        .iter()
        .take(request.options.len())
        .enumerate()
        .map(button);
    vec![discord::CreateActionRow::Buttons(row.collect())]
}
