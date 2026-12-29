use crate::services::discord::a2ui::{CATALOG, DiscordMessage, Surface};
use crate::services::discord::id_bridge;
use adk_runtime::services::discord_http::admitted;
use discord::http::{LightMethod, Request, Route};
use discord::{ChannelId, GuildId, Http, UserId};
use poise::serenity_prelude as discord;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, Lifecycle, PublicationOutcome, RequestRow};
use crate::domain::bot_role::UtilityBotRole;
use crate::services::discord::decision_forums::resolve_or_create;
use crate::services::discord::http::ArchivedPublicPage;
use crate::services::discord::outbound::bot_http::BotHandles;
use crate::services::discord::outbound::o_writer_repost_io::{send_limited, wire_client};
use crate::services::discord::{DiscordBotSettings, Error, SharedData, decision_forums};
use crate::services::tui_o::repost::send::AttemptGuard;

pub const BUTTON: &str = "decision:";
const FORUM_NAME: &str = "decision";
const CLOCK_SKEW_SECS: i64 = 300;

#[derive(Clone, Copy)]
pub struct Audience {
    owner: discord::UserId,
    pub recipient: discord::UserId,
}

impl Audience {
    fn named(settings: &DiscordBotSettings, recipient: Option<&str>) -> Option<Self> {
        let owner = settings.owner_user_id.filter(|id| *id != 0)?;
        let recipient = match recipient {
            Some(id) => (id.parse().ok()).filter(|id| {
                *id != 0 && (*id == owner || settings.allowed_user_ids.contains(id))
            })?,
            None => owner,
        };
        Some(Self {
            owner: discord::UserId::new(owner),
            recipient: discord::UserId::new(recipient),
        })
    }

    pub async fn of(shared: &SharedData, request: &RequestRow) -> Option<Self> {
        let ctx = shared.http.cached_serenity_ctx.get();
        let bot = ctx.map(|ctx| ctx.cache.current_user().id.to_string());
        let posts = request.provider_bot_id.is_none() || request.provider_bot_id == bot;
        let recipient = request.recipient.as_deref().filter(|_| posts);
        let settings = shared.settings.read().await;
        Self::named(&settings, recipient).or_else(|| Self::named(&settings, None))
    }

    pub fn admits(&self, user: &discord::User) -> bool {
        !user.bot && [self.owner, self.recipient].contains(&user.id)
    }
}

pub async fn may_receive(shared: &SharedData, recipient: &str) -> bool {
    Audience::named(&*shared.settings.read().await, Some(recipient)).is_some()
}

async fn target(http: &Http, request: &RequestRow) -> Result<(GuildId, ChannelId), Error> {
    let logical: ChannelId = request.logical_channel_id.parse()?;
    let unavailable = "decision target category unavailable";
    let channel = admitted(logical.to_channel(http)).await?;
    let scope = channel.guild().ok_or(unavailable)?;
    Ok((scope.guild_id, scope.parent_id.ok_or(unavailable)?))
}

fn config() -> crate::config::decisions::DecisionsConfig {
    crate::config::snapshot()
        .map(|c| c.discord.decisions.clone())
        .unwrap_or_default()
}

fn category_allows_ping(category: ChannelId, quiet: &[String]) -> bool {
    !quiet.contains(&category.to_string())
}

pub async fn can_ping(http: &Http, request: &RequestRow) -> bool {
    let quiet = config().quiet_categories;
    quiet.is_empty()
        || target(http, request)
            .await
            .is_ok_and(|(_, id)| category_allows_ping(id, &quiet))
}

pub fn mention(user: Option<UserId>) -> String {
    user.map_or_else(String::new, |id| format!("<@{id}> "))
}

pub fn command(bots: &BotHandles) -> Result<std::sync::Arc<Http>, Error> {
    bots.resolve_utility_bot_http(UtilityBotRole::Command)
        .map_err(|(_, error)| error.into())
}

pub async fn publish(
    pool: &PgPool,
    bots: &BotHandles,
    ctx: &discord::Context,
    request: &RequestRow,
    recipient: discord::UserId,
) -> Result<(), Error> {
    let id = request.request_id;
    let app = ctx
        .http
        .application_id()
        .ok_or("decision bot unavailable")?;
    let (guild, category) = target(&ctx.http, request).await?;
    let config = config();
    let command = command(bots)?;
    let forum =
        resolve_or_create(pool, &command, &config, guild, category, FORUM_NAME, None).await?;
    super::ingress::remember(forum.id);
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
    if !requests::begin_publication(pool, id, forum.id, bot, app.get(), &handles).await? {
        return Ok(());
    }
    let title: String = request.title.chars().take(100).collect();
    let channel = discord::ChannelId::new(forum.id);
    let recipient = category_allows_ping(category, &config.quiet_categories).then_some(recipient);
    let mentions = discord::CreateAllowedMentions::new().users(recipient);
    let sections = sections(request, recipient, "게시 준비 중");
    let message = layout(request, &sections, (&handles, true), mentions)?;
    let body = json!({"name": title, "message": message});
    let posted = if request.images.is_empty() {
        admitted(ctx.http.create_forum_post(channel, &body, None))
            .await
            .map_err(|e| (decision_forums::status(&e), e.to_string()))
    } else {
        post_images(&ctx.http, channel, &body, request).await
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
    body: &Value,
    request: &RequestRow,
) -> Result<discord::GuildChannel, (Option<u16>, String)> {
    use reqwest::multipart::{Form, Part};
    let route = Route::ChannelForumPosts { channel_id };
    let base = http.proxy.as_deref().unwrap_or("https://discord.com");
    let url = (route.path()).replacen("https://discord.com", base.trim_end_matches('/'), 1);
    let client = wire_client(http.proxy.is_some()).map_err(|error| (None, error))?;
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
    let sent = sent.map_err(|outcome| (None, format!("{outcome:?}")))?;
    let refused = |error: reqwest::Error| (error.status().map(|s| s.as_u16()), error.to_string());
    let sent = sent.error_for_status().map_err(refused)?;
    sent.json().await.map_err(refused)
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
        let Ok(starter) = crate::services::discord::http::channel_message_value(
            http,
            id_bridge::channel_id(thread.id),
            starter,
        )
        .await
        else {
            all_read &= thread.id.created_at().unix_timestamp() < since;
            continue;
        };
        let marker = marker(request.request_id);
        let matches = |text: &str| text.ends_with(&marker);
        let components = &starter["components"][0]["components"];
        if components.as_array().is_some_and(|parts| {
            parts
                .iter()
                .any(|part| part["content"].as_str().is_some_and(matches))
        }) {
            requests::settle_publication(pool, request.request_id, receipt(thread.id)).await?;
            return Ok(());
        }
    }
    if !all_read || !requests::withdraw_unposted(pool, request.request_id).await? {
        discussion::scanned(pool, request.request_id, None).await?;
    }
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
        Ok(thread) if closed => {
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
    let refused = (error.and_then(|error| error.downcast_ref::<discord::Error>()))
        .is_some_and(|error| matches!(decision_forums::status(error), Some(403 | 404)));
    if closed || error.is_some() {
        let error = error.map(|error| error.to_string());
        let showed_scores = request
            .options
            .iter()
            .any(|o| o.recommendation_percent.is_some());
        discussion::moderated(
            pool,
            request.request_id,
            error.as_deref(),
            refused,
            showed_scores,
        )
        .await?;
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
    let mut sections = sections(request, None, &status(request));
    let prefix = mention(Some(recipient));
    let revision = request.work_digest.as_ref().map(|_| {
        blake3::hash(sections.join("\n").as_bytes())
            .to_hex()
            .to_string()
    });
    if let Some(previous) = request.rendered.as_deref()
        && previous.strip_prefix(&prefix).unwrap_or(previous)
            == revision.clone().unwrap_or_else(|| sections.join("\n"))
    {
        return parsed(&request.publication.forum_thread_id);
    }
    if can_ping(http, request).await {
        sections[0].insert_str(0, &prefix);
    }
    let thread = open_thread(bots, read_thread(http, request).await?).await?;
    let disabled = request.lifecycle != Lifecycle::Open;
    let starter = parsed(&request.publication.forum_message_id)?;
    let mentions = discord::CreateAllowedMentions::new();
    let controls = (request.button_handles.as_slice(), disabled);
    let mut message = json!(layout(request, &sections, controls, mentions)?);
    message["content"] = Value::Null;
    crate::services::discord::http::dispatch_channel_edit(
        http,
        id_bridge::channel_id(thread),
        starter,
        message,
    )
    .await?;
    discussion::rendered(
        pool,
        request.request_id,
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
            Some("unknown_closed") => "전달 여부 확인 불가",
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
        format!("{by} · <t:{}:f>", at.timestamp())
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

fn sections(request: &RequestRow, recipient: Option<UserId>, status: &str) -> Vec<String> {
    let prefix = mention(recipient);
    let context = if request.work_digest.is_some() {
        adk_runtime::services::remote_agent_mailbox::work::display(&request.context)
    } else {
        request.context.clone()
    };
    let context = format!("{prefix}**{}**\n{context}", request.title);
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
    let asker = format!("{} · ref={}", request.agent_id, request.request_ref);
    let footer = (asker.lines().chain(status.lines()))
        .map(|line| format!("-# {line}\n"))
        .chain([marker(request.request_id)])
        .collect();
    std::iter::once(context)
        .chain(options)
        .chain([footer])
        .map(|section| section.trim().to_owned())
        .collect()
}

fn layout(
    request: &RequestRow,
    sections: &[String],
    (ids, disabled): (&[String], bool),
    mentions: discord::CreateAllowedMentions,
) -> Result<DiscordMessage, Error> {
    let buttons = buttons(request, ids, disabled);
    let mut visible: Vec<_> = (0..buttons.len()).collect();
    if buttons.len() >= 4 && request.work_digest.is_none() {
        visible.sort_by_key(|&i| std::cmp::Reverse(request.options[i].recommendation_percent));
        visible.truncate(2);
    }
    let mut extra = Vec::new();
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
                    Some(button) if !visible.contains(&(n - 1)) => {
                        extra.push(json!(button));
                        text
                    }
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
    if !extra.is_empty() {
        let menu = crate::services::discord::a2ui::overflow(extra);
        parts.push(json!({"type":1,"components":[menu]}));
    }
    if request.multiple && !disabled {
        parts.extend(controls(request, ids)?);
    }
    Ok(DiscordMessage::container(parts, json!(mentions)))
}

pub(super) fn actions(recommended: bool) -> impl Iterator<Item = (usize, &'static str)> {
    ["이대로 결정", "추천대로", "모두 제외"]
        .into_iter()
        .enumerate()
        .filter(move |(_, label)| recommended || *label != "추천대로")
}

pub(super) fn option_label(n: usize, label: &str, multiple: bool) -> String {
    if multiple {
        format!("{n}. {label:.48}")
    } else {
        format!("{n}. {label}").chars().take(80).collect()
    }
}

fn controls(request: &RequestRow, ids: &[String]) -> Result<[Value; 2], Error> {
    let options = (1..).zip(&request.options).map(
        |(n, option)| json!({"value":n.to_string(), "label":option_label(n, &option.label, true)}),
    );
    let draft = request.draft.iter().map(i16::to_string);
    let picker = json!({"id":"root", "component":"ChoicePicker", "variant":"multipleSelection",
        "label":"여러 개를 고를 수 있습니다", "options":options.collect::<Vec<_>>(),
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
    let message =
        crate::services::discord::http::channel_message_value(http, thread, starter).await?;
    let parts = &message["components"][0]["components"];
    let Some(raw) = parts[0]["content"].as_str() else {
        return Ok(false);
    };
    let prefix = mention(Some(owner));
    let expected = sections(request, None, "");
    let button = &parts[2 + index * 2]["accessory"];
    Ok(parts.as_array().is_some_and(|a| a.len() == 7)
        && parts[2]["components"][0]["content"] == expected[1]
        && parts[4]["components"][0]["content"] == expected[2]
        && raw.strip_prefix(&prefix).unwrap_or(raw) == expected[0]
        && button["custom_id"] == request.button_handles[index]
        && button["disabled"] != true
        && button["label"] == ["1. 시작", "2. 거절"][index])
}
