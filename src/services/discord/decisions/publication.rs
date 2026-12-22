use adk_discord::services::discord::a2ui::DiscordMessage;
use discord::http::{LightMethod, Request, Route};
use poise::serenity_prelude as discord;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::runtime::DecisionRuntime;
use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, Lifecycle, PublicationOutcome, RequestRow};
use crate::services::discord::{Error, SharedData, decision_forums};

pub(super) const BUTTON: &str = "decision:";
const FORUM_NAME: &str = "decision";

pub(super) async fn owner(shared: &SharedData) -> Option<discord::UserId> {
    let id = shared.settings.read().await.owner_user_id;
    id.filter(|id| *id != 0).map(discord::UserId::new)
}

pub(super) async fn publish(
    pool: &PgPool,
    registry: &dyn DecisionRuntime,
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
        &*registry.announce().await?,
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
    let title: String = request.title.chars().take(100).collect();
    let channel = discord::ChannelId::new(forum.id);
    let mentions = discord::CreateAllowedMentions::new().users([owner]);
    let rows = buttons(request, &handles, true);
    let sections = sections(request, owner, "게시 준비 중");
    let posted = if request.images.is_empty() {
        let message = discord::CreateMessage::new()
            .content(sections.join(""))
            .allowed_mentions(mentions)
            .components(rows);
        channel
            .create_forum_post(&ctx.http, discord::CreateForumPost::new(title, message))
            .await
            .map_err(|e| (decision_forums::status(&e), e.to_string()))
    } else {
        let message = layout(request, sections, rows, mentions);
        let body = json!({"name": title, "message": message});
        post_images(&ctx.http, channel, body, request)
            .await
            .map_err(|e| (e.status().map(|s| s.as_u16()), e.to_string()))
    };
    let outcome = match posted {
        Ok(thread) => receipt(thread.id),
        Err((status, error)) => match status {
            Some(403) => PublicationOutcome::Rejected("decision_post_forbidden"),
            Some(400 | 401 | 404 | 413 | 422) => {
                PublicationOutcome::Rejected("decision_post_rejected")
            }
            _ => {
                tracing::warn!(%id, %error, "decision starter receipt is unknown");
                return Ok(());
            }
        },
    };
    requests::settle_publication(pool, id, outcome).await?;
    Ok(())
}

async fn post_images(
    http: &discord::Http,
    channel_id: discord::ChannelId,
    body: Value,
    request: &RequestRow,
) -> reqwest::Result<discord::GuildChannel> {
    use reqwest::multipart::{Form, Part};
    let mut form = Form::new().text("payload_json", body.to_string());
    for (index, (image, bytes)) in request.images.iter().zip(&request.uploads).enumerate() {
        let mime = if image.filename.ends_with(".png") {
            "image/png"
        } else {
            "image/jpeg"
        };
        let file = Part::bytes(bytes.clone())
            .file_name(image.filename.clone())
            .mime_str(mime)?;
        form = form.part(format!("files[{index}]"), file);
    }
    let route = Route::ChannelForumPosts { channel_id }.path();
    let base = http.proxy.as_deref().unwrap_or("https://discord.com");
    let url = route.replacen("https://discord.com", base.trim_end_matches('/'), 1);
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .post(url)
        .header(reqwest::header::AUTHORIZATION, http.token())
        .header(reqwest::header::USER_AGENT, discord::USER_AGENT)
        .multipart(form)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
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
        let route = Route::ChannelMessage {
            channel_id: thread.id,
            message_id: thread.id.get().into(),
        };
        let Ok(starter) = http
            .fire::<Value>(Request::new(route, LightMethod::Get))
            .await
        else {
            continue;
        };
        let marker = marker(request.request_id);
        let matches = |text: &str| text.ends_with(&marker);
        let components = &starter["components"][0]["components"];
        if starter["content"].as_str().is_some_and(matches)
            || components.as_array().is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| part["content"].as_str().is_some_and(matches))
            })
        {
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
    registry: &dyn DecisionRuntime,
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
            .edit_thread(&*registry.announce().await?, open)
            .await?;
    }
    Ok(thread)
}

pub(super) async fn project(
    pool: &PgPool,
    registry: &dyn DecisionRuntime,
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
            match registry.announce().await {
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
    registry: &dyn DecisionRuntime,
    http: &discord::Http,
    request: &RequestRow,
    owner: discord::UserId,
) -> Result<discord::ChannelId, Error> {
    let sections = sections(request, owner, &status(request));
    let text = sections.join("");
    if request.rendered.as_deref() == Some(text.as_str()) {
        return parsed(&request.publication.forum_thread_id);
    }
    let thread = open_thread(registry, http, request).await?;
    let disabled = request.lifecycle != Lifecycle::Open;
    let starter = parsed(&request.publication.forum_message_id)?;
    let mentions = discord::CreateAllowedMentions::new();
    let rows = buttons(request, &request.button_handles, disabled);
    if request.images.is_empty() {
        let edit = discord::EditMessage::new()
            .content(&text)
            .allowed_mentions(mentions)
            .components(rows);
        crate::services::discord::http::dispatch_channel_edit(http, thread, starter, edit).await?;
    } else {
        let message = layout(request, sections, rows, mentions);
        crate::services::discord::http::dispatch_channel_edit(http, thread, starter, message)
            .await?;
    }
    discussion::rendered(pool, request.request_id, &text).await?;
    Ok(thread)
}

fn status(request: &RequestRow) -> String {
    let chosen = (request.selected_option.zip(request.selected_at)).map(|(ordinal, at)| {
        let label = (request.options.get(ordinal as usize - 1)).map_or("", |o| o.label.as_str());
        let delivery = match request.delivery.as_deref() {
            _ if request.record_only => "기록됨",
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
    let ended = (request.closed_at).map(|at| {
        let expired = request.expires_at.is_some_and(|due| due <= at);
        let by = if expired {
            "기한이 지나 닫힘"
        } else {
            "요청자가 종료함"
        };
        format!("{by} · <t:{}:f>", at.timestamp())
    });
    let lines: Vec<String> = chosen.into_iter().chain(ended).collect();
    match (lines.is_empty(), request.expires_at) {
        (true, Some(due)) => format!("선택 대기 중 · 기한 <t:{}:f>", due.timestamp()),
        (true, None) => "선택 대기 중".into(),
        (false, _) => lines.join("\n"),
    }
}

fn marker(id: Uuid) -> String {
    format!("-# Decision {id}")
}

pub(super) fn recommendation(percent: Option<i16>) -> String {
    percent.map_or_else(|| "추천 확인 불가".into(), |n| format!("추천 {n}%"))
}

fn sections(request: &RequestRow, owner: discord::UserId, status: &str) -> Vec<String> {
    let mut parts = vec![format!(
        "<@{owner}> **{}**\n{}\n",
        request.title, request.context
    )];
    for (index, option) in request.options.iter().enumerate() {
        let chance = recommendation(option.recommendation_percent);
        let detail = match option.detail.trim() {
            "" => String::new(),
            detail => format!(" — {detail}"),
        };
        parts.push(format!(
            "\n{}. {} ({chance}){detail}",
            index + 1,
            option.label
        ));
    }
    parts.push(format!(
        "\n\n{} · ref={}\n{status}\n{}",
        request.agent_id,
        request.request_ref,
        marker(request.request_id)
    ));
    parts
}

fn layout(
    request: &RequestRow,
    sections: Vec<String>,
    rows: Vec<discord::CreateActionRow>,
    mentions: discord::CreateAllowedMentions,
) -> DiscordMessage {
    let mut parts = Vec::new();
    let mut text = String::new();
    let end = sections.len() - 1;
    for (index, section) in sections.into_iter().enumerate() {
        text.push_str(&section);
        let place = match index {
            0 => Some("context".to_owned()),
            n if n == end => None,
            n => match &request.options[n - 1].key {
                Some(key) => Some(format!("option:{key}")),
                None => continue,
            },
        };
        let items: Vec<_> = request
            .images
            .iter()
            .filter(|image| image.place == place)
            .map(|image| {
                let mut item = json!({"media":{"url":format!("attachment://{}", image.filename)}});
                if let Some(caption) = &image.caption {
                    item["description"] = json!(caption);
                }
                item
            })
            .collect();
        if !items.is_empty() || index == end {
            parts.push(json!({"type":10, "content":text.trim()}));
            text.clear();
        }
        if !items.is_empty() {
            parts.push(json!({"type":12, "items":items}));
        }
    }
    parts.extend(rows.into_iter().map(|row| json!(row)));
    DiscordMessage::container(parts, json!(mentions))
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
