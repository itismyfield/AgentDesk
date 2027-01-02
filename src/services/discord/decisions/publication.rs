use super::recommendation::{actions, option_label};
use crate::services::chat::a2ui::{CATALOG, DiscordMessage, Surface};
use crate::services::chat::ids;
use adk_runtime::services::discord_http::admitted;
use discord::http::{LightMethod, Request, Route};
use discord::{ChannelId, GuildId, Http, UserId};
use futures::future::BoxFuture;
use poise::serenity_prelude as discord;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, Lifecycle, PublicationOutcome, RequestRow};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::chat::decision_forums::{resolve_publication, tags, verify_destination};
use crate::services::chat::http::ArchivedPublicPage;
use crate::services::chat::outbound::bot_http::BotHandles;
use crate::services::chat::outbound::repost::{send_limited, wire_client};
use crate::services::chat::{DiscordBotSettings, Error, SharedData, decision_forums};
use crate::services::tui_o::repost::send::AttemptGuard;

pub const BUTTON: &str = "decision:";
const CLOCK_SKEW_SECS: i64 = 300;

#[derive(Clone, Copy)]
pub struct Audience {
    owner: discord::UserId,
    pub recipient: Option<discord::UserId>,
}

impl Audience {
    fn named(settings: &DiscordBotSettings, recipient: Option<&str>) -> Option<Self> {
        let owner = settings.owner_user_id.filter(|id| *id != 0)?;
        let recipient = match recipient {
            Some(id) => crate::domain::decision_options::registered_recipient(
                owner,
                &settings.allowed_user_ids,
                id,
            ),
            None => Some(owner),
        };
        Some(Self {
            owner: discord::UserId::new(owner),
            recipient: recipient.map(discord::UserId::new),
        })
    }

    pub async fn of(shared: &SharedData, request: &RequestRow) -> Option<Self> {
        let ctx = crate::services::chat::outbound::bot_http::context(&shared.http);
        let bot = ctx.map(|ctx| ctx.cache.current_user().id.to_string());
        let posts = request.provider_bot_id.is_none() || request.provider_bot_id == bot;
        let settings = shared.settings.read().await;
        if !posts {
            return None;
        }
        Self::named(&settings, request.recipient.as_deref())
    }

    pub fn forum_recipient(&self) -> discord::UserId {
        self.recipient.unwrap_or(self.owner)
    }

    pub fn admits(&self, user: &discord::User) -> bool {
        !user.bot && (self.owner == user.id || self.recipient == Some(user.id))
    }
}

type Source = (GuildId, Option<ChannelId>, ChannelId, ChannelId);

async fn target(http: &Http, request: &RequestRow) -> Result<Source, Error> {
    let source: ChannelId = request.target_channel_id.parse()?;
    let logical: ChannelId = request.logical_channel_id.parse()?;
    let unavailable = "decision target category unavailable";
    let scope = admitted(source.to_channel(http))
        .await?
        .guild()
        .ok_or(unavailable)?;
    if scope.id != source {
        return Err(unavailable.into());
    }
    let guild = scope.guild_id;
    let parent = match scope.kind {
        discord::ChannelType::PublicThread
        | discord::ChannelType::PrivateThread
        | discord::ChannelType::NewsThread => {
            let parent = scope.parent_id.ok_or(unavailable)?;
            if parent != logical && source != logical {
                return Err(unavailable.into());
            }
            let actual = admitted(parent.to_channel(http))
                .await?
                .guild()
                .ok_or(unavailable)?;
            if actual.id != parent {
                return Err(unavailable.into());
            }
            actual
        }
        _ if logical == source => scope,
        _ => return Err(unavailable.into()),
    };
    if parent.guild_id != guild
        || !matches!(
            parent.kind,
            discord::ChannelType::Text | discord::ChannelType::News | discord::ChannelType::Forum
        )
    {
        return Err(unavailable.into());
    }
    Ok((guild, parent.parent_id, source, parent.id))
}

fn category_is_quiet(category: Option<ChannelId>, quiet: &[String]) -> bool {
    category.is_some_and(|id| quiet.iter().any(|raw| raw.parse::<u64>() == Ok(id.get())))
}

pub async fn can_ping(http: &Http, request: &RequestRow) -> bool {
    if request.place == "dm" || request.display.as_ref().is_some_and(|d| d.0.quiet) {
        return false;
    }
    let Some((_, category, _, _)) = target(http, request).await.ok() else {
        return false;
    };
    crate::config::snapshot()
        .is_some_and(|c| !category_is_quiet(category, &c.discord.decisions.quiet_categories))
}

fn allowed_mentions(recipient: Option<UserId>) -> discord::CreateAllowedMentions {
    discord::CreateAllowedMentions::new()
        .users(recipient)
        .replied_user(false)
}

pub(super) fn quiet_payload(message: &mut Value) {
    let flags = message["flags"].as_u64().unwrap_or_default();
    message["flags"] = json!(flags | 4096);
    message["allowed_mentions"] = json!({"parse":[],"users":[],"roles":[],"replied_user":false});
}

pub fn mention(user: Option<UserId>) -> String {
    user.map_or_else(String::new, |id| format!("<@{id}> "))
}

pub fn command(bots: &BotHandles) -> Result<std::sync::Arc<Http>, Error> {
    bots.resolve_utility_bot_http(UtilityBotRole::Command)
        .map_err(|(_, error)| error.into())
}

async fn final_destination(
    pool: &PgPool,
    (http, command): (&Http, &Http),
    source: Source,
    destination: (ChannelId, bool, Option<&str>),
    request: &RequestRow,
) -> Result<(), Error> {
    if target(http, request).await? != source {
        return Err("decision source changed".into());
    }
    let (guild, category, source_channel, _) = source;
    let config = crate::config::snapshot().ok_or("decision config unavailable")?;
    verify_destination(
        pool,
        command,
        &config.discord.decisions,
        guild,
        category,
        (
            source_channel,
            !request.related_project || request.project_id.is_some(),
        ),
        destination,
    )
    .await?;
    if target(http, request).await? != source
        || !crate::config::snapshot().is_some_and(|latest| std::sync::Arc::ptr_eq(&latest, &config))
    {
        return Err("decision source or config changed".into());
    }
    Ok(())
}

pub async fn publish(
    pool: &PgPool,
    bots: &BotHandles,
    ctx: &discord::Context,
    request: &RequestRow,
    audience: Audience,
) -> Result<(), Error> {
    if request.scope != request.place {
        return Ok(());
    }
    let id = request.request_id;
    let app = ctx
        .http
        .application_id()
        .ok_or("decision bot unavailable")?;
    let options = request.options.len();
    let controls = if request.multiple { 4 } else { options };
    let handles: Vec<String> = (0..controls)
        .map(|_| {
            let nonce = Uuid::new_v4().simple().to_string();
            match &request.work_digest {
                Some(digest) => format!("{BUTTON}{digest}:{}", &nonce[..20]),
                None => format!("{BUTTON}{nonce}"),
            }
        })
        .collect();
    let bot = ctx.cache.current_user().id.get();
    if request.place == "dm" {
        let Some(recipient) = audience.recipient else {
            requests::claim(pool, id, None, None, (bot, app.get()), &[]).await?;
            return Ok(());
        };
        return publish_dm(
            pool,
            &ctx.http,
            request,
            recipient,
            (bot, app.get()),
            &handles,
        )
        .await;
    }
    let source = target(&ctx.http, request).await?;
    let (guild, category, source_channel, parent_channel) = source;
    let current = crate::config::snapshot().ok_or("decision config unavailable")?;
    let config = &current.discord.decisions;
    let quiet = category_is_quiet(category, &config.quiet_categories);
    let approved_digest = (!quiet)
        .then(|| {
            config
                .root_forums_by_guild
                .get(&guild.to_string())
                .map(|root| root.audience_digest.as_str())
        })
        .flatten();
    let command = command(bots)?;
    let forum = resolve_publication(
        pool,
        &command,
        config,
        guild,
        category,
        source_channel,
        !request.related_project || request.project_id.is_some(),
    )
    .await?;
    super::ingress::remember(forum.id);
    let channel = discord::ChannelId::new(forum.id);
    let destination = (channel, quiet, approved_digest);
    let agent = requests::agent_name(Some(&current), &request.agent_id);
    if !requests::claim_display(
        pool,
        id,
        Some(forum.id),
        None,
        (bot, app.get()),
        &handles,
        (&agent, quiet),
    )
    .await?
    {
        return Ok(());
    }
    let mut claimed = requests::load_place(pool, id, "forum")
        .await?
        .ok_or("decision publication unavailable")?;
    if claimed.project_id != request.project_id
        || claimed.related_project != request.related_project
        || !claimed
            .display
            .as_ref()
            .is_some_and(|d| d.0.project_id == claimed.project_id)
    {
        requests::settle_publication(
            pool,
            id,
            PublicationOutcome::Rejected("decision_project_changed"),
        )
        .await?;
        return Ok(());
    }
    let workspace_changed = claimed.workspace_id != request.workspace_id;
    let request = &mut claimed;
    let mut tag = {
        let c = &current;
        let node = c
            .cluster
            .node_name()
            .map(|n| crate::services::platform::lasting_node_name(&n))
            .unwrap_or_default();
        let parent = (parent_channel != source_channel).then(|| parent_channel.to_string());
        let workspace = if request.related_project {
            request.workspace_id.as_deref()
        } else {
            tags::channel_workspace(c, &request.target_channel_id, parent.as_deref(), &node)
        };
        let workspace = if workspace_changed { None } else { workspace };
        if workspace.is_some()
            && final_destination(pool, (&ctx.http, &command), source, destination, request)
                .await
                .is_err()
        {
            requests::settle_publication(
                pool,
                id,
                PublicationOutcome::Rejected("decision_destination_changed"),
            )
            .await?;
            return Ok(());
        }
        match tags::prepare(pool, &command, channel, c, workspace).await {
            Ok(tag) => tag,
            Err(_) => {
                requests::settle_publication(
                    pool,
                    id,
                    PublicationOutcome::Rejected("decision_forum_requires_tag"),
                )
                .await?;
                return Ok(());
            }
        }
    };
    let title: String = request.title.chars().take(100).collect();
    let body = |row: &RequestRow, tag: Option<u64>, quiet: bool| -> Result<Value, Error> {
        let recipient = (!quiet).then_some(audience.forum_recipient());
        let parts = sections(row, recipient, "게시 준비 중");
        let mut message = json!(layout(
            row,
            &parts,
            (&handles, true),
            allowed_mentions(recipient)
        )?);
        if quiet {
            quiet_payload(&mut message);
        }
        let mut payload = json!({"name": title, "message": message});
        if let Some(tag) = tag {
            payload["applied_tags"] = json!([tag.to_string()]);
        }
        Ok(payload)
    };
    let posted = loop {
        let latest = requests::load_place(pool, id, "forum")
            .await?
            .ok_or("decision publication unavailable")?;
        if latest.project_id != request.project_id
            || latest.related_project != request.related_project
            || latest.display.as_ref().map(|d| &d.0) != request.display.as_ref().map(|d| &d.0)
            || latest.lifecycle != Lifecycle::Open
            || final_destination(pool, (&ctx.http, &command), source, destination, &latest)
                .await
                .is_err()
        {
            requests::settle_publication(
                pool,
                id,
                PublicationOutcome::Rejected("decision_destination_changed"),
            )
            .await?;
            return Ok(());
        }
        if latest.workspace_id != request.workspace_id {
            tag = None;
        }
        let posted = post_thread(&ctx.http, channel, &body(request, tag, quiet)?, request).await;
        if matches!(&posted, Err((Some(400), _, true))) && tag.take().is_some() {
            continue;
        }
        if let Some(fallback) = image_fallback(pool, request, &handles, &posted).await? {
            *request = fallback;
            continue;
        }
        break posted;
    };
    let outcome = match posted {
        Ok(thread) => receipt(thread.id),
        Err((status, error, _)) => match status {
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

async fn publish_dm(
    pool: &PgPool,
    http: &Http,
    request: &RequestRow,
    recipient: UserId,
    identity: (u64, u64),
    handles: &[String],
) -> Result<(), Error> {
    let id = request.request_id;
    let channel = match admitted(recipient.create_dm_channel(http)).await {
        Ok(channel) => channel.id,
        Err(error) if matches!(decision_forums::status(&error), Some(400 | 401 | 403 | 404)) => {
            requests::claim(pool, id, None, None, identity, handles).await?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let body = |row: &RequestRow| -> Result<Value, Error> {
        let parts = sections(row, None, "게시 준비 중");
        let message = layout(row, &parts, (handles, true), allowed_mentions(None))?;
        Ok(json!(message))
    };
    let current = crate::config::snapshot();
    let agent = requests::agent_name(current.as_deref(), &request.agent_id);
    if !requests::claim_display(
        pool,
        id,
        None,
        Some(channel.get()),
        identity,
        handles,
        (&agent, true),
    )
    .await?
    {
        return Ok(());
    }
    let request = requests::load_place(pool, id, "dm")
        .await?
        .ok_or("decision publication unavailable")?;
    let payload = body(&request)?;
    let sent = post_direct(http, channel, &payload, &request).await;
    let sent = if let Some(fallback) = image_fallback(pool, &request, handles, &sent).await? {
        post_direct(http, channel, &body(&fallback)?, &fallback).await
    } else {
        sent
    };
    let outcome = match sent {
        Ok(message) => PublicationOutcome::Disabled {
            thread_id: channel.get(),
            message_id: message.id.get(),
        },
        Err((Some(400 | 401 | 403 | 404 | 413 | 422), _, _)) => {
            PublicationOutcome::Rejected("decision_dm_forbidden")
        }
        Err(_) => return Ok(()),
    };
    requests::settle_place(pool, id, "dm", outcome).await?;
    Ok(())
}

type PostError = (Option<u16>, String, bool);
type Posted<'a, T> = BoxFuture<'a, Result<T, PostError>>;

fn post_error(e: discord::Error) -> PostError {
    let tag = matches!(&e, discord::Error::Http(discord::http::HttpError::UnsuccessfulRequest(e)) if e.status_code.as_u16() == 400 && e.error.code == 50035 && !e.error.errors.is_empty() && e.error.errors.iter().all(|err| err.path.split('.').next() == Some("applied_tags")));
    (decision_forums::status(&e), e.to_string(), tag)
}

fn post_thread<'a>(
    http: &'a Http,
    channel: ChannelId,
    body: &'a Value,
    request: &'a RequestRow,
) -> Posted<'a, discord::GuildChannel> {
    Box::pin(async move {
        if !request.images.is_empty() {
            return post_images(http, channel, body, request).await;
        }
        admitted(http.create_forum_post(channel, body, None))
            .await
            .map_err(post_error)
    })
}

fn post_direct<'a>(
    http: &'a Http,
    channel: ChannelId,
    body: &'a Value,
    request: &'a RequestRow,
) -> Posted<'a, discord::Message> {
    Box::pin(async move {
        if !request.images.is_empty() {
            return post_images(http, channel, body, request).await;
        }
        crate::services::chat::http::post_message(http, ids::channel_id(channel), body)
            .await
            .map_err(post_error)
    })
}

async fn image_fallback<T>(
    pool: &PgPool,
    request: &RequestRow,
    handles: &[String],
    result: &Result<T, PostError>,
) -> Result<Option<RequestRow>, Error> {
    if request.images.is_empty() || !matches!(result, Err((Some(400 | 413), _, false))) {
        return Ok(None);
    }
    let missing: Vec<_> = request
        .images
        .iter()
        .map(|image| {
            let name = image
                .caption
                .as_deref()
                .or_else(|| {
                    image
                        .place
                        .as_deref()
                        .and_then(|p| p.strip_prefix("option:"))
                })
                .unwrap_or(&image.filename);
            (name.to_owned(), "올리지 못함")
        })
        .collect();
    let notice = super::images::missing_line(&missing);
    let Some(context) = requests::omit_rejected_project_images(
        pool,
        request.request_id,
        &request.place,
        handles,
        &notice,
    )
    .await?
    else {
        return Ok(None);
    };
    let mut fallback = request.clone();
    fallback.images.clear();
    fallback.uploads.clear();
    fallback.context = context;
    Ok(Some(fallback))
}

async fn post_images<T: serde::de::DeserializeOwned>(
    http: &discord::Http,
    channel_id: discord::ChannelId,
    body: &Value,
    request: &RequestRow,
) -> Result<T, PostError> {
    use reqwest::multipart::{Form, Part};
    let route = if request.place == "dm" {
        Route::ChannelMessages { channel_id }
    } else {
        Route::ChannelForumPosts { channel_id }
    };
    let base = http.proxy.as_deref().unwrap_or("https://discord.com");
    let url = (route.path()).replacen("https://discord.com", base.trim_end_matches('/'), 1);
    let client = wire_client(http.proxy.is_some()).map_err(|error| (None, error, false))?;
    let build = || {
        let mut form = Form::new().text("payload_json", body.to_string());
        for (index, (image, bytes)) in request.images.iter().zip(&request.uploads).enumerate() {
            let mime = if image.filename.ends_with(".png") {
                "image/png"
            } else {
                "image/jpeg"
            };
            let file = Part::bytes(bytes.clone())
                .file_name(image.filename.clone())
                .mime_str(mime)
                .map_err(|error| error.to_string())?;
            form = form.part(format!("files[{index}]"), file);
        }
        let post = (client.post(&url))
            .header(reqwest::header::AUTHORIZATION, http.token())
            .header(reqwest::header::USER_AGENT, discord::USER_AGENT)
            .multipart(form);
        post.build().map_err(|error| error.to_string())
    };
    let post = Request::new(route, LightMethod::Post);
    let guard = AttemptGuard::until(None);
    let sent = send_limited((http, &client), &post, build, &guard, None).await;
    let sent = sent.map_err(|outcome| (None, format!("{outcome:?}"), false))?;
    let refused =
        |error: reqwest::Error| (error.status().map(|s| s.as_u16()), error.to_string(), false);
    if sent.status().as_u16() == 400 {
        let detail = sent.json::<Value>().await.ok();
        let tag = detail.is_some_and(|d| {
            d["code"] == 50035
                && d["errors"].as_object().is_some_and(|errors| {
                    errors.len() == 1 && errors.get("applied_tags").is_some_and(Value::is_object)
                })
        });
        return Err((
            Some(400),
            "decision multipart post rejected".to_owned(),
            tag,
        ));
    }
    let sent = sent.error_for_status().map_err(refused)?;
    sent.json().await.map_err(refused)
}

pub fn chat_reply(post: &requests::Publication) -> Option<Value> {
    let thread = post.forum_thread_id.as_deref()?;
    let forum = match &post.guild_id {
        Some(guild) => format!("[결정 포럼](<https://discord.com/channels/{guild}/{thread}>)"),
        None => format!("결정 포럼 <#{thread}>"),
    };
    Some(json!({
        "chat_reply": format!("{forum}에 올렸어요. 답을 기다릴게요."),
        "chat_instruction": "채팅에는 chat_reply 문장만 그대로 쓴다."
    }))
}

fn receipt(thread: discord::ChannelId) -> PublicationOutcome<'static> {
    PublicationOutcome::Disabled {
        thread_id: thread.get(),
        message_id: thread.get(),
    }
}

pub async fn reconcile(
    pool: &PgPool,
    http: &discord::Http,
    request: &RequestRow,
) -> Result<(), Error> {
    if request.place == "dm" {
        return reconcile_dm(pool, http, request).await;
    }
    let forum: discord::ChannelId = parsed(&request.publication.forum_id)?;
    let discord::Channel::Guild(channel) = admitted(forum.to_channel(http)).await? else {
        return Err("decision forum unavailable".into());
    };
    let active = admitted(http.get_guild_active_threads(channel.guild_id)).await?;
    let mut threads = active.threads;
    let since = request.created_at.timestamp() - CLOCK_SKEW_SECS;
    let mut before: Option<discord::Timestamp> = None;
    let mut all_read = loop {
        let mut params = vec![("limit", "100".to_owned())];
        params.extend(before.map(|at| ("before", at.to_string())));
        let route = Route::ChannelArchivedPublicThreads { channel_id: forum };
        let page = Request::new(route, LightMethod::Get).params(Some(params));
        let page = admitted(http.fire::<ArchivedPublicPage>(page)).await?;
        let archived_at = |t: &discord::GuildChannel| t.thread_metadata?.archive_timestamp;
        let oldest = page.threads.iter().filter_map(archived_at).min();
        threads.extend(page.threads);
        match oldest {
            _ if !page.has_more => break true,
            Some(at) if at.unix_timestamp() < since => break true,
            Some(at) if before.is_none_or(|last| at < last) => before = Some(at),
            _ => break false,
        }
    };
    for thread in threads {
        let author = thread.owner_id.map(|id| id.to_string());
        if thread.parent_id != Some(forum) || author != request.provider_bot_id {
            continue;
        }
        let starter = thread.id.get().into();
        let Ok(starter) = crate::services::chat::http::channel_message_value(
            http,
            ids::channel_id(thread.id),
            starter,
        )
        .await
        else {
            all_read &= thread.id.created_at().unix_timestamp() < since;
            continue;
        };
        if marked(&starter, request.request_id) {
            requests::settle_publication(pool, request.request_id, receipt(thread.id)).await?;
            return Ok(());
        }
    }
    if !all_read || !requests::withdraw_unposted(pool, request.request_id).await? {
        discussion::scanned(pool, request.request_id, None).await?;
    }
    Ok(())
}

fn marked(message: &Value, id: Uuid) -> bool {
    let marker = marker(id);
    message["components"][0]["components"]
        .as_array()
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|p| p["content"].as_str().is_some_and(|s| s.ends_with(&marker)))
        })
}

async fn reconcile_dm(pool: &PgPool, http: &Http, request: &RequestRow) -> Result<(), Error> {
    let channel_id: discord::ChannelId = parsed(&request.dm_channel_id)?;
    let mut before = None;
    loop {
        let mut params = vec![("limit", "100".to_string())];
        params.extend(before.map(|id: discord::MessageId| ("before", id.to_string())));
        let query = Request::new(Route::ChannelMessages { channel_id }, LightMethod::Get)
            .params(Some(params));
        let page = admitted(http.fire::<Vec<Value>>(query)).await?;
        let mut oldest = None;
        for message in &page {
            let id: discord::MessageId = message["id"]
                .as_str()
                .ok_or("missing message id")?
                .parse()?;
            oldest = Some(oldest.map_or(id, |last: discord::MessageId| last.min(id)));
            if message["author"]["id"].as_str() == request.provider_bot_id.as_deref()
                && marked(message, request.request_id)
            {
                let receipt = PublicationOutcome::Disabled {
                    thread_id: channel_id.get(),
                    message_id: id.get(),
                };
                requests::settle_place(pool, request.request_id, "dm", receipt).await?;
                return Ok(());
            }
        }
        if page.len() < 100
            || oldest.is_some_and(|id| {
                id.created_at().unix_timestamp() < request.created_at.timestamp() - CLOCK_SKEW_SECS
            })
        {
            break;
        }
        if before.is_some_and(|last| oldest >= Some(last)) {
            return Err("incomplete DM history".into());
        }
        before = oldest;
    }
    requests::dm_absent(pool, request.request_id).await?;
    Ok(())
}

pub fn parsed<T: std::str::FromStr>(id: &Option<String>) -> Result<T, Error> {
    let id = id.as_deref().and_then(|id| id.parse().ok());
    id.ok_or_else(|| "decision publication id unavailable".into())
}

pub async fn read_thread(
    http: &discord::Http,
    request: &RequestRow,
) -> Result<discord::GuildChannel, Error> {
    let thread: discord::ChannelId = parsed(&request.publication.forum_thread_id)?;
    let discord::Channel::Guild(current) = admitted(thread.to_channel(http)).await? else {
        return Err("decision thread unavailable".into());
    };
    if current.parent_id.map(|id| id.to_string()) != request.publication.forum_id {
        return Err("decision thread moved".into());
    }
    Ok(current)
}

pub async fn open_thread(
    bots: &BotHandles,
    current: discord::GuildChannel,
) -> Result<discord::ChannelId, Error> {
    let thread = current.id;
    if (current.thread_metadata).is_some_and(|thread| thread.archived || thread.locked) {
        let open = discord::EditThread::new().archived(false).locked(false);
        let http = command(bots)?;
        admitted(thread.edit_thread(&*http, open)).await?;
    }
    Ok(thread)
}

pub async fn project(
    pool: &PgPool,
    bots: &BotHandles,
    http: &discord::Http,
    request: &RequestRow,
    recipient: discord::UserId,
) -> Result<(), Error> {
    let closed = request.lifecycle == Lifecycle::Closed;
    if !request.moderation_due || (closed && request.moderated_at.is_some()) {
        return Ok(());
    }
    let projected = render(pool, bots, http, request, recipient).await;
    let projected = match projected {
        Ok(thread) if closed && request.place == "forum" => {
            let end = discord::EditThread::new().archived(true).locked(true);
            match command(bots) {
                Ok(command) => (thread.edit_thread(&*command, end).await)
                    .map(drop)
                    .map_err(Error::from),
                Err(error) => Err(error),
            }
        }
        projected => projected.map(drop),
    };
    let error = projected.as_ref().err();
    if error
        .and_then(|e| e.downcast_ref::<discord::Error>())
        .is_some_and(crate::services::chat::http::is_missing_message_or_channel)
    {
        discussion::close_deleted_post(pool, request.request_id, &request.place).await?;
        return Ok(());
    }
    let refused = (error.and_then(|error| error.downcast_ref::<discord::Error>()))
        .is_some_and(|error| matches!(decision_forums::status(error), Some(403 | 404)));
    if closed || error.is_some() {
        let error = error.map(|error| error.to_string());
        let showed_scores = request
            .options
            .iter()
            .any(|o| o.recommendation_percent.is_some());
        discussion::moderated(pool, request, error.as_deref(), refused, showed_scores).await?;
    }
    projected
}

async fn render(
    pool: &PgPool,
    bots: &BotHandles,
    http: &discord::Http,
    request: &RequestRow,
    recipient: discord::UserId,
) -> Result<discord::ChannelId, Error> {
    let pinged = can_ping(http, request).await.then_some(recipient);
    let mut redacted;
    let display = if request
        .display
        .as_ref()
        .is_some_and(|d| d.0.project_id.is_some() && d.0.project_id != request.project_id)
    {
        redacted = request.clone();
        if let Some(snapshot) = &mut redacted.display {
            snapshot.0.project_name = None;
            snapshot.0.item_title = None;
        }
        &redacted
    } else {
        request
    };
    let sections = sections(display, pinged, &status(request));
    let dm = request.place == "dm";
    let channel = if dm {
        &request.dm_channel_id
    } else {
        &request.publication.forum_thread_id
    };
    let revision = request.work_digest.as_ref().map(|_| {
        blake3::hash(sections.join("\n").as_bytes())
            .to_hex()
            .to_string()
    });
    if let Some(previous) = request.rendered.as_deref()
        && previous == revision.clone().unwrap_or_else(|| sections.join("\n"))
    {
        return parsed(channel);
    }
    let thread = if dm {
        parsed(channel)?
    } else {
        open_thread(bots, read_thread(http, request).await?).await?
    };
    let disabled = request.lifecycle != Lifecycle::Open;
    let starter = parsed(if dm {
        &request.dm_message_id
    } else {
        &request.publication.forum_message_id
    })?;
    let mentions = allowed_mentions(None);
    let controls = (request.button_handles.as_slice(), disabled);
    let mut message = json!(layout(request, &sections, controls, mentions)?);
    message["content"] = Value::Null;
    crate::services::chat::http::dispatch_channel_edit(
        http,
        ids::channel_id(thread),
        starter,
        message,
    )
    .await?;
    discussion::rendered(
        pool,
        request,
        &revision.unwrap_or_else(|| sections.join("\n")),
    )
    .await?;
    Ok(thread)
}

fn status(request: &RequestRow) -> String {
    let chosen = (request.selected_options.as_ref().zip(request.selected_at)).map(|(picks, at)| {
        let names = names(request, picks);
        let delivery = match request.delivery.as_deref() {
            _ if request.record_only => "기록됨",
            Some("delivered") => "세션에 전달됨",
            Some("failed" | "closing") => "세션에 전달하지 못함",
            Some("unknown_closed") => "전달 여부 미확인",
            _ => "세션 전달 대기 중",
        };
        format!("선택: {names} · <t:{}:f> · {delivery}", at.timestamp())
    });
    let ended = (request.closed_at).map(|at| {
        let expired = request.expires_at.is_some_and(|due| due <= at);
        let by = if expired {
            "기한이 지나 닫힘"
        } else {
            "요청자가 종료함"
        };
        let conclusion = request.conclusion.as_deref().unwrap_or_default();
        format!("{by} · <t:{}:f> · {conclusion}", at.timestamp())
    });
    let lines: Vec<String> = chosen.into_iter().chain(ended).collect();
    match (lines.is_empty(), request.expires_at) {
        (true, Some(due)) => format!("선택 대기 중 · 기한 <t:{}:f>", due.timestamp()),
        (true, None) if request.draft.is_empty() => "선택 대기 중".into(),
        (true, None) => format!(
            "선택 대기 중 · 확정 전 선택: {}",
            names(request, &request.draft)
        ),
        (false, _) => lines.join("\n"),
    }
}

pub fn names(request: &RequestRow, picks: &[i16]) -> String {
    let names: Vec<_> = (1..)
        .zip(&request.options)
        .filter(|(n, _)| picks.contains(n))
        .map(|(n, option)| format!("{n}. {}", option.label))
        .collect();
    if names.is_empty() {
        return "모두 제외".into();
    }
    names.join(", ")
}

fn marker(id: Uuid) -> String {
    format!("-# Decision {id}")
}

pub fn recommendation(percent: Option<i16>) -> String {
    percent.map_or_else(|| "추천 확인 불가".into(), |n| format!("추천 {n}%"))
}

fn neutral_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| match c {
        '@' => '＠', '<' => '＜', '>' => '＞', '*' => '∗', '_' => '＿',
        '`' => '｀', '~' => '～', '|' => '｜', '[' => '［', ']' => '］',
        '(' => '（', ')' => '）', '#' => '＃', '\\' => '＼',
        c if c.is_control() || c.is_whitespace() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}') => ' ',
        c => c,
    }).collect();
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_units(value: &str, limit: usize) -> String {
    let mut left = limit;
    value
        .chars()
        .take_while(|c| {
            let Some(rest) = left.checked_sub(c.len_utf16()) else {
                return false;
            };
            left = rest;
            true
        })
        .collect()
}

fn heading(request: &RequestRow, budget: usize) -> Option<String> {
    let snapshot = &request.display.as_ref()?.0;
    if snapshot.version != 2 {
        return None;
    }
    let agent = neutral_name(&snapshot.agent_name);
    let project = snapshot
        .project_name
        .as_deref()
        .map(neutral_name)
        .filter(|name| !name.is_empty());
    let item = snapshot
        .item_title
        .as_deref()
        .map(neutral_name)
        .filter(|name| !name.is_empty());
    let mut name = if agent.is_empty() {
        neutral_name(&request.agent_id)
    } else {
        agent
    };
    if let Some(project) = project {
        name.push_str(" · ");
        name.push_str(&project);
    }
    if let Some(item) = item {
        name.push_str(if snapshot.project_name.is_some() {
            " / "
        } else {
            " · "
        });
        name.push_str(&item);
    }
    let cap = budget.min(512).max(1);
    Some(if name.encode_utf16().count() > cap {
        truncate_units(&name, cap.saturating_sub(1)) + "…"
    } else {
        name
    })
}

fn sections(request: &RequestRow, recipient: Option<UserId>, status: &str) -> Vec<String> {
    let prefix = mention(recipient);
    let context = if request.work_digest.is_some() {
        adk_runtime::services::remote_agent_mailbox::work::display(&request.context)
    } else {
        request.context.clone()
    };
    let context = if request.display.as_ref().is_some_and(|d| d.0.version == 2) {
        let suffix = recipient.map_or_else(String::new, |id| format!(" <@{id}>"));
        format!("**{}**{suffix}\n{context}", request.title)
    } else {
        format!("{prefix}**{}**\n{context}", request.title)
    };
    let options = request.options.iter().enumerate().map(|(index, option)| {
        let chance = match (request.multiple, option.recommended) {
            (false, _) if request.work_digest.is_some() => String::new(),
            (false, _) => format!(" · {}", recommendation(option.recommendation_percent)),
            (true, true) => " · 추천".into(),
            (true, false) => String::new(),
        };
        format!(
            "**{}. {}**{chance}\n{}",
            index + 1,
            option.label,
            option.detail.trim()
        )
    });
    let asker = if request.display.as_ref().is_some_and(|d| d.0.version == 2) {
        format!("ref={}", request.request_ref)
    } else {
        format!("{} · ref={}", request.agent_id, request.request_ref)
    };
    let mut parts: Vec<_> = std::iter::once(context)
        .chain(options)
        .map(|section| section.trim().to_owned())
        .collect();
    let mut footer: String = (asker.lines().chain(status.lines()))
        .map(|line| format!("-# {line}\n"))
        .collect();
    let marker = marker(request.request_id);
    let used: usize = parts.iter().map(|s| s.encode_utf16().count()).sum();
    if let Some(name) = heading(
        request,
        4000usize.saturating_sub(
            used.saturating_sub(recipient.map_or(0, |id| mention(Some(id)).len()))
                + marker.len()
                + 1060,
        ),
    ) {
        parts[0].insert_str(0, &format!("{name}\n"));
    }
    let used: usize = parts.iter().map(|s| s.encode_utf16().count()).sum();
    let limit = 4000usize.saturating_sub(used + marker.len() + 24);
    if footer.encode_utf16().count() > limit {
        let mut left = limit.saturating_sub(2);
        footer = footer
            .chars()
            .take_while(|c| {
                let Some(rest) = left.checked_sub(c.len_utf16()) else {
                    return false;
                };
                left = rest;
                true
            })
            .collect();
        footer.push_str("…\n");
    }
    parts.push(footer + &marker);
    parts
}

fn layout(
    request: &RequestRow,
    sections: &[String],
    (ids, disabled): (&[String], bool),
    mentions: discord::CreateAllowedMentions,
) -> Result<DiscordMessage, Error> {
    let buttons = buttons(request, ids, disabled);
    let mut parts = Vec::new();
    let end = sections.len() - 1;
    for (index, section) in sections.iter().enumerate() {
        let text = json!({"type":10, "content":section});
        let (part, place) = match index {
            0 => (text, Some("context".to_owned())),
            n if n == end => (text, None),
            n => {
                let key = request.options[n - 1].key.as_deref().unwrap_or_default();
                let part = match buttons.get(n - 1) {
                    Some(button) => json!({"type":9, "components":[text], "accessory":button}),
                    None => text,
                };
                (part, Some(format!("option:{key}")))
            }
        };
        if index > 0 && (!request.multiple || [1, end].contains(&index)) {
            parts.push(json!({"type":14}));
        }
        parts.push(part);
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
        if !items.is_empty() {
            parts.push(json!({"type":12, "items":items}));
        }
    }
    if request.multiple && !disabled {
        parts.extend(controls(request, ids)?);
    }
    Ok(DiscordMessage::container(parts, json!(mentions)))
}

fn controls(request: &RequestRow, ids: &[String]) -> Result<[Value; 2], Error> {
    let options = (1..).zip(&request.options).map(
        |(n, option)| json!({"value":n.to_string(), "label":option_label(n, &option.label, true)}),
    );
    let draft = request.draft.iter().map(i16::to_string);
    let picker = json!({"id":"root", "component":"ChoicePicker", "variant":"multipleSelection",
        "label":"여러 개를 고를 수 있어요.", "options":options.collect::<Vec<_>>(),
        "value":{"@path":"/draft"}});
    let surface = Surface::new(&json!({"version":"1.0", "createSurface":{
        "surfaceId":"decision", "catalogId":CATALOG, "components":[picker],
        "dataModel":{"draft":draft.collect::<Vec<_>>()}}}))?;
    let mut menu = json!(surface.render(|_| ids[0].clone())?.message);
    let recommended = request.options.iter().any(|option| option.recommended);
    let buttons: Vec<_> = actions(recommended)
        .filter_map(|(index, label)| {
            ids.get(index + 1)
                .map(|id| discord::CreateButton::new(id).label(label))
        })
        .collect();
    let buttons = json!({"type":1, "components":buttons});
    Ok([menu["components"][0]["components"][0].take(), buttons])
}

fn buttons(request: &RequestRow, ids: &[String], disabled: bool) -> Vec<discord::CreateButton> {
    let options = request.options.iter().zip(ids).enumerate();
    options
        .filter(|_| !request.multiple)
        .map(|(index, (option, id))| {
            discord::CreateButton::new(id)
                .label(option_label(index + 1, &option.label, false))
                .disabled(disabled)
        })
        .collect()
}

pub async fn verified_card(
    http: &Http,
    owner: UserId,
    request: &RequestRow,
    index: usize,
) -> Result<bool, Error> {
    let thread = parsed(&request.publication.forum_thread_id)?;
    let starter = parsed(&request.publication.forum_message_id)?;
    let message = crate::services::chat::http::channel_message_value(http, thread, starter).await?;
    let parts = &message["components"][0]["components"];
    let Some(raw) = parts[0]["content"].as_str() else {
        return Ok(false);
    };
    let version = request.display.as_ref().map_or(1, |d| d.0.version);
    let expected = sections(request, None, "");
    let heading_ok = match version {
        1 => raw.strip_prefix(&mention(Some(owner))).unwrap_or(raw) == expected[0],
        2 => {
            raw == expected[0]
                || (!request.display.as_ref().is_some_and(|d| d.0.quiet)
                    && raw == sections(request, Some(owner), "")[0])
        }
        _ => false,
    };
    if index > 1 || request.button_handles.len() != 2 || expected.len() != 4 {
        return Ok(false);
    }
    let controls = buttons(request, &request.button_handles, false);
    if controls.len() != 2 {
        return Ok(false);
    }
    Ok(
        message["id"].as_str() == request.publication.forum_message_id.as_deref()
            && message["author"]["id"].as_str() == request.provider_bot_id.as_deref()
            && message["components"]
                .as_array()
                .is_some_and(|a| a.len() == 1)
            && message["components"][0]["type"] == 17
            && parts.as_array().is_some_and(|a| a.len() == 7)
            && [10, 14, 9, 14, 9, 14, 10]
                .into_iter()
                .enumerate()
                .all(|(n, kind)| parts[n]["type"] == kind)
            && parts[6]["content"]
                .as_str()
                .is_some_and(|value| value.ends_with(&marker(request.request_id)))
            && heading_ok
            && controls.iter().enumerate().all(|(n, control)| {
                let part = &parts[2 + n * 2];
                let button = &part["accessory"];
                let expected_control = json!(control);
                part["components"]
                    .as_array()
                    .is_some_and(|values| values.len() == 1)
                    && part["components"][0]["type"] == 10
                    && part["components"][0]["content"] == expected[n + 1]
                    && button["type"] == expected_control["type"]
                    && button["style"] == expected_control["style"]
                    && button["custom_id"] == request.button_handles[n]
                    && button["disabled"] != true
                    && button["label"] == ["1. 시작", "2. 거절"][n]
            }),
    )
}
