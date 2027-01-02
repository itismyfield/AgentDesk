use super::ids;
use crate::db::chat_cards::{self as cards, Card, View};
use crate::domain::human_input::{resend_message, resend_token};
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::a2ui::{Phase, Surface, SurfaceError};
use crate::services::chat::cards::receipt::{
    self, At, By, CONTINUE, MISSING_FILES, NOTICE, Opened, Receipt, ResendAttachments, binding,
    bound, bound_agent, continuation_token, menu_token, publish_button, resend_model,
};
use crate::services::chat::discord_a2ui;
use crate::services::chat::input::start::attachments::AttachmentDescriptor;
use crate::services::chat::outbound::bot_http;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::questions::Input;
use crate::services::chat::queue::retained_notice::{ResendInput, UNCONFIRMED_NOTICE};
use axum::http::StatusCode as Code;
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{
    ActionRowComponent, ComponentInteraction, ComponentInteractionDataKind as Kind, Context, Http,
    Message, ModalInteraction, User,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;

use super::{
    Data, Error, SharedData,
    formatting::text_reply,
    http::{RESEND_ID, dispatch_channel_card, dispatch_channel_edit, dispatch_channel_files},
    pg_wakeup, session_runtime,
    shared_state::{OriginalInput, PortFuture, RuntimeHttpCache},
    status::HealthRegistry,
};
use crate::services::channel_roles::config_projection::find_channel_binding;

#[path = "button_cards/auto.rs"]
pub(super) mod auto;
#[cfg(any(test, all(unix, feature = "test-support")))]
#[path = "button_cards/fixtures.rs"]
pub mod fixtures;
#[path = "button_cards/owned_messages.rs"]
mod owned_messages;
#[cfg(any(test, all(unix, feature = "test-support")))]
#[path = "button_cards/tests.rs"]
pub mod tests;

pub async fn delete_owned_message(
    registry: &HealthRegistry,
    pool: &PgPool,
    agent: &str,
    parent: ChannelId,
    channel: ChannelId,
    message: MessageId,
) -> Result<(), (Code, &'static str)> {
    let denied = (Code::FORBIDDEN, "channel_not_owned");
    let (_, provider) = binding(parent)
        .filter(|(owner, _)| owner == agent)
        .ok_or(denied)?;
    let http = registry
        .shared_for_provider_on_channel(&provider, parent)
        .await
        .and_then(|s| bot_http::bot(&s.http))
        .ok_or((Code::SERVICE_UNAVAILABLE, "bot_unavailable"))?;
    if channel != parent
        && (binding(channel).is_some()
            || session_runtime::checked_thread_parent(&turn_io(&http), channel)
                .await
                .map_err(|_| (Code::FORBIDDEN, "thread_parent_unverified"))?
                != Some(parent))
    {
        return Err(denied);
    }
    owned_messages::delete_verified(&http, pool, channel, message).await
}

async fn logical(registry: &HealthRegistry, id: ChannelId) -> Option<ChannelId> {
    if let Some(parent) = session_runtime::known_thread_parent(id) {
        return Some(parent.into());
    }
    if find_channel_binding(&crate::config::runtime_config_optional()?, id, None).is_some() {
        return Some(id);
    }
    for (_, shared) in registry.unbound_runtime_snapshot().await.entries {
        if let Some(http) = bot_http::bot(&shared.http)
            && let Ok(Some(parent)) =
                session_runtime::checked_thread_parent(&turn_io(&http), id).await
        {
            return Some(parent);
        }
    }
    None
}

#[derive(Debug)]
pub enum PostError {
    Invalid(SurfaceError),
    InteractiveBotMismatch,
    Status(Code),
}

impl From<Code> for PostError {
    fn from(value: Code) -> Self {
        Self::Status(value)
    }
}

pub async fn post(
    registry: &HealthRegistry,
    pool: &PgPool,
    id: ChannelId,
    card: &Value,
    bot: Option<&str>,
    until: Option<DateTime<Utc>>,
) -> Result<Value, PostError> {
    let parent = logical(registry, id).await.ok_or(Code::FORBIDDEN)?;
    let (agent, provider) = binding(parent).ok_or(Code::FORBIDDEN)?;
    let http = match bot {
        Some(bot) => super::outbound::send_gate::resolve_manual_bot_http(
            registry,
            bot,
            id,
            &Default::default(),
        )
        .await
        .map_err(|(status, _)| crate::utils::http_status::parse_health_status_code(status))?,
        None => registry
            .shared_for_provider_on_channel(&provider, parent)
            .await
            .and_then(|s| bot_http::bot(&s.http))
            .ok_or(Code::SERVICE_UNAVAILABLE)?,
    };
    let target = (agent.as_str(), provider.as_str());
    let result = publish(pool, &http, (id, parent), target, card, (bot, until)).await;
    if let Err(error) = &result {
        let reason = match error {
            PostError::Invalid(_) => "invalid_card",
            PostError::InteractiveBotMismatch => "interactive_card_requires_channel_bot",
            PostError::Status(code) => code.as_str(),
        };
        tracing::warn!(
            channel = id.get(),
            agent = target.0,
            provider = target.1,
            reason,
            "card post failed"
        );
    }
    result
}

async fn publish(
    pool: &PgPool,
    http: &Http,
    channels: (ChannelId, ChannelId),
    target: (&str, &str),
    card: &Value,
    bot: (Option<&str>, Option<DateTime<Utc>>),
) -> Result<Value, PostError> {
    let token = uuid::Uuid::new_v4().simple().to_string();
    publish_card(pool, http, channels, target, card, &token, bot).await
}

impl SharedData {
    #[cfg(unix)]
    pub(crate) async fn unanswered_input_notice(
        &self,
        channel: ChannelId,
        message: u64,
        original: Option<crate::services::turn_orchestrator::PendingQueueItem>,
        unconfirmed: bool,
    ) -> Result<(), String> {
        use crate::services::chat::queue::retained_notice;
        let (excerpt, input) = retained_notice::original(original, channel, message);
        self.unanswered_notice(channel, message, excerpt, input, unconfirmed)
            .await
    }

    pub(crate) async fn unanswered_notice(
        &self,
        channel: ChannelId,
        message: u64,
        mut excerpt: String,
        item: Option<ResendInput>,
        unconfirmed: bool,
    ) -> Result<(), String> {
        use crate::services::chat::queue::retained_notice;
        use crate::services::tui_input::input_key::is_real_discord_message_id_value;
        let pool = self.pg_pool.as_ref().ok_or("missing card storage")?;
        let token = resend_token(message);
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM discord_chat_cards WHERE card_token=$1)",
        )
        .bind(&token)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        let cached = self
            .http
            .channel_cache()
            .and_then(|cache| (cache.info)(channel));
        let info = match cached {
            Some(info) => Some(info),
            None => self
                .channel(channel)
                .await
                .ok()
                .flatten()
                .filter(|c| c.id == channel),
        };
        let guild = info
            .as_ref()
            .map_or_else(|| "@me".into(), |c| c.guild_id.to_string());
        let parent = info
            .filter(|c| c.kind == crate::domain::channel::ChannelKind::Thread)
            .and_then(|c| c.parent_id)
            .or_else(|| session_runtime::known_thread_parent(channel).map(ChannelId::new))
            .unwrap_or(channel);
        let reference = is_real_discord_message_id_value(message).then_some(message);
        let notice = |excerpt: &str, can_resend: bool| {
            let mut text = if unconfirmed {
                retained_notice::UNCONFIRMED_NOTICE
            } else {
                "이 글에 대한 답을 마치지 못했어요."
            }
            .to_owned();
            if !excerpt.is_empty() {
                text.push_str(&format!("\n> {excerpt}"));
            }
            if can_resend {
                text.push_str("\n자동으로 다시 보내지 않아요. 24시간 안에 ‘다시 보내기’ 버튼을 누르면 다시 보내요. 이미 시작한 일이 두 번 실행될 수 있어요.");
            } else {
                text.push('\n');
                text.push_str(retained_notice::NO_AUTO_RESEND);
                text.push_str("\n원래 글에서 다시 보내 주세요.");
            }
            if let Some(id) = reference {
                text.push_str(&format!(
                    "\n<https://discord.com/channels/{guild}/{channel}/{id}>"
                ));
            }
            text
        };
        let Some(agent) = bound_agent(parent) else {
            return self
                .lifecycle_notice(
                    channel,
                    reference.map(MessageId::new),
                    &notice(&excerpt, false),
                    token,
                    format!("restart-{message}"),
                    Some("답을 마치지 못한 글"),
                )
                .await
                .map(drop);
        };
        let http = bot_http::owner_bot(&self.http)?;
        let model = match item {
            #[cfg(unix)]
            Some(ResendInput::Queued(mut item)) => {
                use crate::services::chat::input::input_payload::busy_body;
                let uploads = std::mem::take(&mut item.pending_uploads);
                let prompt = busy_body(channel.get(), &item, Some(pool)).await?;
                Some(resend_model(prompt, uploads))
            }
            Some(ResendInput::Text(text)) => Some(resend_model(text, Vec::new())),
            Some(ResendInput::Discord) if reference.is_some() => {
                let (read, at) = (
                    self.messenger(channel).original,
                    (channel, MessageId::new(message)),
                );
                if let Ok(original) = read(&self.http, at).await
                    && let Ok((preview, model)) = original_input(at, original, None).await
                {
                    excerpt = preview;
                    Some(model)
                } else {
                    None
                }
            }
            _ => None,
        };
        let notice = notice(&excerpt, model.is_some());
        let components = if model.is_some() {
            json!([
                {"id":"root","component":"Column","children":["notice","send"]},
                {"id":"notice","component":"Text","text":notice},
                {"id":"send","component":"Button","child":"label","action":{"event":{"name":"resend"}}},
                {"id":"label","component":"Text","text":"다시 보내기"}
            ])
        } else {
            json!([{"id":"root","component":"Text","text":notice}])
        };
        let card = json!({"version":"1.0","createSurface":{
            "surfaceId":"resend","catalogId":crate::services::chat::a2ui::CATALOG,"oneShot":true,
            "dataModel":model.unwrap_or_else(|| json!({})),"components":components
        }});
        publish_card(
            pool,
            &http,
            (channel, parent),
            (&agent, self.provider.as_str()),
            &card,
            &token,
            (None, None),
        )
        .await
        .map(drop)
        .map_err(|e| format!("{e:?}"))
    }
}

async fn publish_card(
    pool: &PgPool,
    http: &Http,
    (id, parent): (ChannelId, ChannelId),
    (agent, provider): (&str, &str),
    card: &Value,
    token: &str,
    (bot, until): (Option<&str>, Option<DateTime<Utc>>),
) -> Result<Value, PostError> {
    let resend = resend_message(token);
    let surface = match resend {
        Some(_) => Surface::publication(card),
        None => Surface::posted(card),
    };
    let surface = surface.map_err(PostError::Invalid)?;
    let mut ids = Vec::new();
    let send = async |mut body: Value| {
        if let Some(message) = resend {
            body["nonce"] = json!(format!("resend{message:016x}"));
            body["enforce_nonce"] = json!(true);
            body["allowed_mentions"]["replied_user"] = json!(false);
            if crate::services::tui_input::input_key::is_real_discord_message_id_value(message) {
                body["message_reference"] =
                    json!({"message_id":message.to_string(),"fail_if_not_exists":false});
            }
        }
        dispatch_channel_card(http, id, &body)
            .await
            .map_err(|_| Code::BAD_GATEWAY)
    };
    let rendered = discord_a2ui::card(&surface, token, 0, Phase::Live);
    let fallback = rendered.is_err();
    let controls = !surface.controls().map_err(PostError::Invalid)?.is_empty();
    if controls && bot.is_some_and(|name| !bot_http::bot_names_match(provider, name)) {
        return Err(PostError::InteractiveBotMismatch);
    }
    let keep = async |message: u64, fragments: &[i64]| {
        let shown = resend.is_none().then_some(cards::Shown {
            kind: if controls { "card" } else { "view" },
            view: if fallback { "text" } else { "card" },
            until,
        });
        let at = (id.get(), (parent != id).then_some(parent.get()), message);
        let kept = cards::keep_fragments(
            pool,
            token,
            at,
            (agent, provider),
            surface.snapshot(),
            shown,
            fragments,
        );
        matches!(kept.await, Ok(true))
    };
    match rendered {
        Ok(rendered) => {
            let message = if rendered.charts.is_empty() {
                send(json!(rendered.message)).await?
            } else {
                let mut files = Vec::new();
                for (i, chart) in rendered.charts.iter().enumerate() {
                    let png = chart.png().map_err(|_| Code::INTERNAL_SERVER_ERROR)?;
                    files.push((format!("chart-{i}.png"), png, "image/png"));
                }
                dispatch_channel_files(http, id, json!(rendered.message), files).await?
            };
            if !keep(message.id.get(), &[]).await {
                if controls
                    && resend.is_none()
                    && let Ok(closed) = discord_a2ui::card(&surface, token, 0, Phase::Disabled)
                {
                    let _ = dispatch_channel_edit(
                        http,
                        id,
                        ids::message_id(message.id),
                        closed.message,
                    )
                    .await;
                }
                return Err(Code::SERVICE_UNAVAILABLE.into());
            }
            ids.push(message.id.get());
        }
        Err(reason) if controls && !crate::config::snapshot().is_some_and(|c| c.mobile.cards) => {
            return Err(PostError::Invalid(reason));
        }
        Err(_) => {
            for content in surface.fallback().map_err(PostError::Invalid)? {
                let body = json!({"content":content,"allowed_mentions":{"parse":[]}});
                ids.push(send(body).await?.id.get());
            }
            let Some((first, rest)) = ids.split_first() else {
                return Err(Code::BAD_REQUEST.into());
            };
            let fragments: Vec<i64> = rest.iter().map(|id| *id as i64).collect();
            if resend.is_none() && !keep(*first, &fragments).await {
                return Err(Code::SERVICE_UNAVAILABLE.into());
            }
        }
    }
    let ids: Vec<_> = ids.into_iter().map(|id| id.to_string()).collect();
    tracing::info!(
        channel = id.get(),
        parent = parent.get(),
        agent,
        provider,
        message_ids = ?ids,
        fallback,
        controls = controls && !fallback,
        "card posted"
    );
    Ok(json!({"ok":true,"message_ids":ids,"fallback":fallback,
        "hint":"카드에 있는 내용은 답에 다시 쓰지 말고 카드에 없는 것만 쓴다"}))
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Refusal(&'static str);

async fn original_input(
    at: (ChannelId, MessageId),
    original: OriginalInput,
    on_press: Option<&Data>,
) -> Result<(String, Value), Refusal> {
    use super::input::dispatch::attachment::prepare_catch_up_uploads;
    use super::input::input_payload::render_input_chunks;
    if original.attachments.is_empty() && original.text.trim().is_empty() {
        return Err(Refusal(super::http::MISSING_ORIGINAL));
    }
    let mut excerpt = crate::services::chat::queue::retained_notice::excerpt(&original.text);
    let uploads = if original.attachments.is_empty() {
        Vec::new()
    } else if let Some(data) = on_press {
        prepare_catch_up_uploads(&data.shared, &data.provider, at, &original.attachments)
            .await
            .map_err(|_| Refusal(MISSING_FILES))?
    } else {
        if excerpt.is_empty() {
            excerpt = "첨부 파일".into();
        }
        return Ok((excerpt, json!({})));
    };
    let prompt = render_input_chunks(&[], original.quote, original.text);
    Ok((excerpt, resend_model(prompt, uploads)))
}

pub async fn stored_files(
    data: &Data,
    at: (ChannelId, MessageId),
    files: &[AttachmentDescriptor],
    prompt: String,
) -> Result<ResendAttachments, &'static str> {
    use super::input::dispatch::attachment::prepare_catch_up_uploads;
    let uploads = prepare_catch_up_uploads(&data.shared, &data.provider, at, files)
        .await
        .map_err(|_| MISSING_FILES)?;
    Ok(ResendAttachments::new(uploads, prompt))
}

pub async fn stored_prompt(
    data: &Data,
    at: (ChannelId, MessageId),
    files: &[AttachmentDescriptor],
    prompt: String,
) -> Result<String, &'static str> {
    if files.is_empty() {
        return Ok(prompt);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or(MISSING_FILES)?;
    stored_files(data, at, files, prompt)
        .await?
        .prepare(pool, at.0)
        .await
        .ok_or(MISSING_FILES)
}

const SENDS_LATER: &str =
    "지금은 준비 중이라, 준비되는 대로 한 번 보낼게요. 다시 누르지 않아도 돼요.";

pub async fn resend_pressed(
    data: &Data,
    press: u64,
    at: (ChannelId, MessageId),
    original: OriginalInput,
    parent: Option<ChannelId>,
) -> String {
    match Box::pin(resend_press(data, press, at, original, parent)).await {
        Ok(answer) => answer,
        Err(error) => match error.downcast_ref::<Refusal>() {
            Some(reason) => reason.0.into(),
            None => {
                tracing::warn!(%error, "menu resend unconfirmed");
                UNCONFIRMED_NOTICE.into()
            }
        },
    }
}

async fn resend_press(
    data: &Data,
    press: u64,
    (channel, message): (ChannelId, MessageId),
    original: OriginalInput,
    parent: Option<ChannelId>,
) -> Result<String, Error> {
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let closed = || "다시 보내지 못했어요. 이 채널은 지금 글을 받지 않아요.".to_owned();
    let Some(agent) = bound_agent(parent.unwrap_or(channel)) else {
        return Ok(closed());
    };
    let user = original.author.get();
    let (_, mut model) = Box::pin(original_input((channel, message), original, Some(data))).await?;
    model["source"] = json!(message.to_string());
    let token = menu_token(press);
    let provider = data.provider.as_str();
    let place = (channel.get(), parent.map(ChannelId::get), press);
    publish_button(
        pool,
        &token,
        place,
        (&agent, provider),
        (NOTICE, "다시 보내기"),
    )
    .await?;
    cards::displayed(pool, &token, 0, View::Hidden).await?;
    let at = At {
        token: &token,
        revision: 0,
        index: 0,
        channel,
        message: press.into(),
    };
    let Some(mut card) = receipt::open(pool, at, provider, bound).await? else {
        return Ok(closed());
    };
    card.surface
        .apply(&json!({"version":"1.0","updateDataModel":{"surfaceId":NOTICE,"value":model}}))?;
    match receipt::accept(pool, By::Discord(user), card, Input::Button).await? {
        Receipt::Recorded(token) => {
            let sent = Box::pin(data.shared.deliver_card_answer(pool, &token)).await;
            let unanswered = sent.is_err_and(|error| {
                tracing::warn!(%error, "menu resend delivery deferred");
                error.is::<receipt::Unanswered>()
            });
            let (state, refused) = receipt::delivery(pool, &token).await?;
            Ok(match state.as_str() {
                "confirmed" => "다시 보냈어요.".into(),
                "pending" if !unanswered => SENDS_LATER.into(),
                "pending" | "unknown" => UNCONFIRMED_NOTICE.into(),
                _ => refused.unwrap_or_else(closed),
            })
        }
        Receipt::Lost | Receipt::Invalid => Ok(closed()),
    }
}

fn may_resend(i: &ComponentInteraction, thread: bool) -> bool {
    use poise::serenity_prelude::Permissions;
    let send = if thread {
        Permissions::SEND_MESSAGES_IN_THREADS
    } else {
        Permissions::SEND_MESSAGES
    };
    matches!(i.data.kind, Kind::Button)
        && i.member
            .as_ref()
            .and_then(|m| m.permissions)
            .is_some_and(|p| p.contains(send))
}

fn pressed_at<'a>(
    id: &'a str,
    prefix: &str,
    channel: ChannelId,
    message: MessageId,
) -> Option<At<'a>> {
    let fields: Vec<_> = id.split(':').collect();
    let [kind, token, revision, index] = fields.as_slice() else {
        return None;
    };
    if *kind != prefix || token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(At {
        token,
        revision: revision.parse().ok()?,
        index: index.parse().ok()?,
        channel,
        message,
    })
}

async fn open_resend(
    i: &ComponentInteraction,
    source: Option<(&Arc<Http>, &Data)>,
    card: &mut Opened<'_>,
    message: u64,
) -> Result<bool, Error> {
    let channel = card.at.channel;
    if !may_resend(i, card.parent != channel.get()) {
        if card.surface.id() == NOTICE {
            return Err(Refusal("여기에 글을 보낼 권한이 없어요.").into());
        }
        return Ok(false);
    }
    if card.surface.id() == NOTICE || card.surface.model()["input"].is_null() {
        if !crate::domain::human_input::is_real_discord_message_id_value(message) {
            return Ok(false);
        }
        let (_, data) = source.ok_or("missing Discord client")?;
        let at = (channel, MessageId::new(message));
        let read = data.shared.messenger(channel).original;
        let original = read(&data.shared.http, at).await.map_err(Refusal)?;
        let settings = data.shared.settings.read().await;
        if !settings.allows_human_input(original.author.get()) {
            return Err(Refusal(super::http::UNAUTHORIZED_ORIGINAL).into());
        }
        drop(settings);
        let (_, model) = original_input(at, original, Some(data)).await?;
        card.surface
            .apply(&json!({"version":"1.0","updateDataModel":{
            "surfaceId":card.surface.id(),"value":model}}))?;
    }
    Ok(true)
}

async fn accept(
    pool: &PgPool,
    i: &ComponentInteraction,
    provider: &str,
    source: Option<(&Arc<Http>, &Data)>,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<String>, Error> {
    let input = match &i.data.kind {
        Kind::Button | Kind::Unknown(26) => Input::Button,
        Kind::StringSelect { values } => Input::Choice {
            values: values.clone(),
        },
        _ => return Ok(None),
    };
    let id = i.data.custom_id.as_str();
    let channel = ids::channel_id(i.channel_id);
    let message = ids::message_id(i.message.id);
    let resend = id
        .strip_prefix(RESEND_ID)
        .and_then(|id| id.parse::<u64>().ok())
        .filter(|id| crate::domain::human_input::is_real_discord_message_id_value(*id));
    let token;
    let at = if matches!(i.data.kind, Kind::Button)
        && (resend.is_some() || id == "a2c:continue" && provider == "claude")
    {
        let logical = crate::services::chat::outbound::channel::interaction_binding(
            channel,
            i.channel.as_ref(),
        );
        let parent = match (logical, resend, source) {
            (None, Some(_), Some((http, _))) => {
                session_runtime::checked_thread_parent(&turn_io(http), channel)
                    .await
                    .map_err(|_| Refusal("이 채널의 권한을 확인할 수 없어요."))?
            }
            _ => logical.filter(|id| *id != channel),
        };
        let Some(agent) = bound_agent(parent.unwrap_or(channel)) else {
            return Ok(None);
        };
        if resend.is_some() && !may_resend(i, parent.is_some()) {
            return Err(Refusal("여기에 글을 보낼 권한이 없어요.").into());
        }
        let (own, button) = match resend {
            Some(id) => (resend_token(id), (NOTICE, "다시 보내기")),
            None => (continuation_token(message.get()), CONTINUE),
        };
        token = own;
        let place = (channel.get(), parent.map(ChannelId::get), message.get());
        publish_button(pool, &token, place, (&agent, provider), button).await?;
        At {
            token: &token,
            revision: 0,
            index: 0,
            channel,
            message,
        }
    } else {
        match pressed_at(id, "a2c", channel, message) {
            Some(at) => at,
            None => return Ok(None),
        }
    };
    let Some(mut card) = receipt::open(pool, at, provider, enabled).await? else {
        return Ok(None);
    };
    if let Some(message) = resend_message(at.token)
        && !open_resend(i, source, &mut card, message).await?
    {
        return Ok(None);
    }
    let taken = receipt::accept(pool, By::Discord(i.user.id.get()), card, input).await?;
    Ok(match taken {
        Receipt::Recorded(token) => Some(token),
        Receipt::Lost | Receipt::Invalid => None,
    })
}

pub(super) fn draw_card<'a>(
    cache: &'a RuntimeHttpCache,
    pool: &'a PgPool,
    token: &'a str,
    card: &'a Card,
) -> PortFuture<'a, Result<(), String>> {
    Box::pin(async move {
        let Some(http) = bot_http::bot(cache) else {
            return Ok(());
        };
        let drawn = project(pool, &http, token, card, cache).await;
        drawn.map_err(|error| error.to_string())
    })
}

async fn project(
    pool: &PgPool,
    http: &Http,
    token: &str,
    card: &Card,
    cache: &RuntimeHttpCache,
) -> Result<(), Error> {
    let paused = &cache.archived_cards;
    paused.remove_if(token, |_, activity| activity.signaled());
    if paused.contains_key(token) {
        if card.closed {
            cards::displayed(pool, token, card.revision, View::Hidden).await?;
            paused.remove(token);
        }
        return Ok(());
    }
    let surface = Surface::publication(&card.snapshot)?;
    let done = card.delivery_state != "pending";
    let shown = card.revision - i64::from(!done);
    if card.discord_view != "card" {
        if done {
            cards::displayed(pool, token, shown, View::Shown).await?;
        }
        return Ok(());
    }
    let phase = match (card.delivery_state.as_str(), &card.refused) {
        ("pending", _) => Phase::Pressed("보내는 중", card.pressed as usize),
        ("unknown", _) => Phase::Pressed("전달 여부 미확인", card.pressed as usize),
        (_, Some(reason)) => Phase::Refused(reason),
        ("confirmed", _) if card.closed => Phase::Pressed("보냄", card.pressed as usize),
        _ if card.closed => Phase::Disabled,
        _ => Phase::Live,
    };
    let Ok(rendered) = discord_a2ui::card(&surface, token, card.revision, phase) else {
        return Ok(cards::displayed(pool, token, shown, View::Hidden).await?);
    };
    let mut body = json!(rendered.message);
    let id = ChannelId::new(card.channel_id as u64);
    let message = MessageId::new(card.card_message_id as u64);
    let agent_channel = (token == receipt::answer_token(message.get())).then_some(id);
    if agent_channel.is_some() {
        let message = adk_runtime::services::discord_http::admitted(
            http.get_message(ids::sdk_channel(id), ids::sdk_message(message)),
        )
        .await;
        let message = match message {
            Err(e) if super::decision_forums::status(&e) == Some(404) => {
                return Ok(cards::displayed(pool, token, card.revision, View::Deleted).await?);
            }
            Err(e) if super::decision_forums::status(&e) == Some(403) => {
                return Ok(cards::displayed(pool, token, card.revision, View::Hidden).await?);
            }
            message => message?,
        };
        if message.components.iter().any(|row| row.components.iter().any(|control| !matches!(control,
            ActionRowComponent::Button(b) if json!(b)["custom_id"].as_str().is_some_and(|id| id.starts_with(&format!("a2c:{token}:")))))) {
            cards::displayed(pool, token, shown, View::Hidden).await?;
            return Ok(());
        }
        body = auto::edit(
            card,
            phase,
            &message,
            body["components"][0]["components"].take(),
        );
    } else if card.automatic && card.closed {
        body = json!({"content":"계정이 바뀌어 자동으로 이어 가요","embeds":[],"components":[]});
    } else if token == continuation_token(card.card_message_id as u64)
        || resend_message(token).is_some() && surface.id() == NOTICE
    {
        body = json!({"components":[body["components"][0]["components"][0]]});
        if let Some(notice) = &card.restored_notice {
            body["content"] = json!(notice);
            let embed = crate::domain::outbound::intent::notice_embed("모델 확인");
            body = super::http::with_embed(body, Some(&embed));
        }
        if let Some(reason) = &card.refused {
            body["components"][0]["components"][0]["label"] = json!(reason);
        }
    } else if resend_message(token).is_some() && card.closed {
        body["components"] = json!([{"type":10,"content":"다시 보냈어요."}]);
    }
    let activity = pg_wakeup::subscribe_thread(pool, id.get());
    let edit = super::http::patch_message::<Message>(http, id, message, body, agent_channel);
    let view = match edit.await {
        Ok(_) => View::Shown,
        Err(e) if super::http::is_archived_thread(&e) => {
            if !card.closed {
                paused.insert(token.to_owned(), activity);
                return Ok(());
            }
            View::Hidden
        }
        Err(e) => match (super::decision_forums::status(&e), card.app) {
            (Some(404), _) => {
                return Ok(cards::displayed(pool, token, card.revision, View::Deleted).await?);
            }
            (Some(403), _) => {
                return Ok(cards::displayed(pool, token, card.revision, View::Hidden).await?);
            }
            (Some(400), true) if done => View::Hidden,
            _ => return Err(e.into()),
        },
    };
    cards::displayed(pool, token, shown, view).await?;
    Ok(())
}

async fn allowed(data: &Data, user: &User) -> bool {
    let id = user.id.get();
    !user.bot && data.shared.settings.read().await.allows_human_input(id)
}

async fn open_form(i: &ComponentInteraction, data: &Data) -> Result<Option<Value>, Error> {
    if !matches!(i.data.kind, Kind::Button) || !allowed(data, &i.user).await {
        return Ok(None);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let (channel, message) = (ids::channel_id(i.channel_id), ids::message_id(i.message.id));
    let Some(at) = pressed_at(&i.data.custom_id, "a2m", channel, message) else {
        return Ok(None);
    };
    let Some(card) = receipt::open(pool, at, data.provider.as_str(), bound).await? else {
        return Ok(None);
    };
    if discord_a2ui::card(&card.surface, at.token, at.revision, Phase::Live).is_err() {
        return Ok(None);
    }
    let id = format!("a2m:{}:{}:{}", at.token, at.revision, at.index);
    Ok(card
        .form()?
        .map(|form| json!({"type":9,"data":discord_a2ui::modal_data(&form.form, &id)})))
}

async fn submit(m: &ModalInteraction, data: &Data) -> Result<bool, Error> {
    if !allowed(data, &m.user).await {
        return Ok(false);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let Some(message) = &m.message else {
        return Ok(false);
    };
    let (channel, message) = (ids::channel_id(m.channel_id), ids::message_id(message.id));
    let Some(at) = pressed_at(&m.data.custom_id, "a2m", channel, message) else {
        return Ok(false);
    };
    let Some(card) = receipt::open(pool, at, data.provider.as_str(), bound).await? else {
        return Ok(false);
    };
    let mut values = serde_json::Map::new();
    for row in &m.data.components {
        let [ActionRowComponent::InputText(input)] = row.components.as_slice() else {
            return Ok(false);
        };
        let value = input.value.as_deref().unwrap_or_default();
        if values
            .insert(input.custom_id.clone(), json!(value))
            .is_some()
        {
            return Ok(false);
        }
    }
    let by = By::Discord(m.user.id.get());
    match receipt::accept(pool, by, card, Input::Form { values }).await? {
        Receipt::Recorded(token) => data.shared.deliver_card_answer(pool, &token).await,
        Receipt::Lost | Receipt::Invalid => Ok(false),
    }
}

pub async fn modal_submit(ctx: &Context, m: &ModalInteraction, data: &Data) -> Result<(), Error> {
    if !m.data.custom_id.starts_with("a2m:") {
        return Ok(());
    }
    m.defer_ephemeral(ctx).await?;
    let answer = match submit(m, data).await {
        Ok(true) => "입력을 기록했어요.",
        Ok(false) => "지금은 이 입력을 받을 수 없어요.",
        Err(error) => {
            tracing::warn!(%error,"card form unconfirmed");
            crate::services::chat::queue::retained_notice::UNCONFIRMED_NOTICE
        }
    };
    m.edit_response(ctx, text_reply::edit().content(answer))
        .await?;
    Ok(())
}

async fn select(http: &Arc<Http>, i: &ComponentInteraction, data: &Data) -> Result<bool, Error> {
    if !allowed(data, &i.user).await {
        return Ok(false);
    }
    if let Some(id) = i.data.custom_id.strip_prefix("a2c:handoff:") {
        if !matches!(i.data.kind, Kind::Button) {
            return Ok(false);
        }
        let registry = data.shared.health_registry().ok_or("missing registry")?;
        let press = bot_http::clients(&registry)
            .handoff_handler()
            .ok_or("missing handoff")?;
        let source = format!("{}-{}", i.channel_id, i.message.id);
        return Ok(press(id.to_owned(), source).await.map_err(Refusal)?);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let Some(token) = accept(pool, i, data.provider.as_str(), Some((http, data)), bound).await?
    else {
        return Ok(false);
    };
    data.shared.deliver_card_answer(pool, &token).await
}

fn copy_parts(text: &str) -> Option<Vec<&str>> {
    fn split(mut text: &str, prefer_lines: bool) -> Option<Vec<&str>> {
        use crate::domain::message_split::{
            DISCORD_MSG_LIMIT, byte_index_at_discord_message_units, discord_message_units,
        };
        let mut parts = Vec::new();
        while discord_message_units(text) > DISCORD_MSG_LIMIT {
            if parts.len() == 4 {
                return None;
            }
            let mut end = byte_index_at_discord_message_units(text, DISCORD_MSG_LIMIT);
            if prefer_lines && let Some(newline) = text[..end].rfind('\n') {
                end = newline + 1;
            }
            let (head, rest) = text.split_at(end);
            parts.push(head);
            text = rest;
        }
        parts.push(text);
        Some(parts)
    }
    split(text, true).or_else(|| split(text, false))
}

async fn copy_pressed(i: &ComponentInteraction, data: &Data) -> Result<Option<String>, Error> {
    if !matches!(i.data.kind, Kind::Button | Kind::Unknown(26)) || !allowed(data, &i.user).await {
        return Ok(None);
    }
    let (channel, message) = (ids::channel_id(i.channel_id), ids::message_id(i.message.id));
    let Some(at) = pressed_at(&i.data.custom_id, "a2y", channel, message) else {
        return Ok(None);
    };
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let Some(card) = receipt::open_copy(pool, at, data.provider.as_str(), bound).await? else {
        return Ok(None);
    };
    Ok(card.copy_text(at.index)?)
}

async fn copy_response(ctx: &Context, i: &ComponentInteraction, data: &Data) -> Result<(), Error> {
    use poise::serenity_prelude::{CreateAllowedMentions, CreateAttachment};
    i.defer_ephemeral(ctx).await?;
    let edit = text_reply::edit().allowed_mentions(CreateAllowedMentions::new());
    let text = match copy_pressed(i, data).await {
        Ok(Some(text)) => text,
        Ok(None) | Err(_) => {
            i.edit_response(ctx, edit.content("지금은 이 글을 불러올 수 없어요."))
                .await?;
            return Ok(());
        }
    };
    let Some(parts) = copy_parts(&text) else {
        i.edit_response(
            ctx,
            edit.new_attachment(CreateAttachment::bytes(text.into_bytes(), "copy.txt")),
        )
        .await?;
        return Ok(());
    };
    if let Some((first, rest)) = parts.split_first() {
        i.edit_response(ctx, edit.content(*first)).await?;
        for part in rest {
            let reply = text_reply::followup()
                .ephemeral(true)
                .allowed_mentions(CreateAllowedMentions::new())
                .content(*part);
            i.create_followup(ctx, reply).await?;
        }
    }
    Ok(())
}

pub async fn component(
    ctx: &Context,
    i: &ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if i.data.custom_id.starts_with("a2y:") {
        copy_response(ctx, i, data).await?;
        return Ok(true);
    }
    if i.data.custom_id.starts_with("a2m:") {
        let callback =
            tokio::time::timeout(std::time::Duration::from_millis(2000), open_form(i, data)).await;
        let body = match callback {
            Ok(Ok(Some(body))) => body,
            _ => json!({"type":4,"data":{"flags":64,"content":"지금은 이 양식을 열 수 없어요."}}),
        };
        ctx.http
            .create_interaction_response(i.id, &i.token, &body, Vec::new())
            .await?;
        return Ok(true);
    }
    if !i.data.custom_id.starts_with("a2c:") {
        return Ok(false);
    }
    i.defer(ctx).await?;
    let answer = match select(&ctx.http, i, data).await {
        Ok(true) => return Ok(true),
        Ok(false) if i.data.custom_id.starts_with(RESEND_ID) => {
            "이미 처리했거나 다시 보낼 권한이 없어요."
        }
        Ok(false) => super::decisions::discussion::REFUSED,
        Err(error) => {
            if let Some(reason) = error.downcast_ref::<Refusal>() {
                reason.0
            } else {
                tracing::warn!(%error,"card action unconfirmed");
                crate::services::chat::queue::retained_notice::UNCONFIRMED_NOTICE
            }
        }
    };
    super::picker_components::private_followup(ctx, i, answer).await?;
    Ok(true)
}
