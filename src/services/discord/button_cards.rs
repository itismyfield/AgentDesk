use super::ids;
use super::models::canonical_known_model;
use crate::db::chat_cards::{self as cards, View};
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::a2ui::{Control, Phase, Surface, SurfaceError};
use crate::services::chat::outbound::bot_http;
use crate::services::chat::outbound::channel::turn_io;
use crate::services::chat::queue::retained_notice::ResendInput;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::turn_summary_line::quota::claude_account_changed;
use axum::http::StatusCode as Code;
use chrono::{DateTime, Utc};
use poise::serenity_prelude::{
    ActionRowComponent, ComponentInteraction, ComponentInteractionDataKind as Kind, Context, Http,
    ModalInteraction, User,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{Arc, atomic::Ordering};

use super::{
    Data, Error, SharedData,
    formatting::text_reply,
    http::{RESEND_ID, dispatch_channel_card, dispatch_channel_edit, dispatch_channel_files},
    pg_wakeup, session_runtime,
    shared_state::{ClaudeTurn, RuntimeHttpCache},
    status::HealthRegistry,
};
use crate::domain::provider::ProviderKind;
use crate::services::{
    channel_roles::config_projection::{
        binding_provider, channel_has_agent_binding, find_channel_binding,
    },
    session_forwarding::encode_path_segment,
};

#[path = "button_cards/app.rs"]
pub mod app;
#[path = "button_cards/auto.rs"]
pub(super) mod auto;
#[cfg(any(test, all(unix, feature = "test-support")))]
#[path = "button_cards/fixtures.rs"]
pub mod fixtures;
#[path = "button_cards/owned_messages.rs"]
mod owned_messages;
#[cfg(test)]
#[path = "button_cards/tests.rs"]
mod tests;

fn bound_agent(id: ChannelId) -> Option<String> {
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, ..) = find_channel_binding(&cfg, id, None)?;
    Some(agent.id.clone())
}

fn binding(id: ChannelId) -> Option<(String, ProviderKind)> {
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, key, ch) = find_channel_binding(&cfg, id, None)?;
    Some((agent.id.clone(), binding_provider(agent, key, ch)?))
}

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

const RESEND: u64 = 1;
const NOTICE: &str = "resend-notice";
const MISSING_FILES: &str = "첨부 파일을 찾을 수 없어요. 원래 글에서 다시 보내 주세요.";

fn resend_token(message: u64) -> String {
    uuid::Uuid::from_u64_pair(RESEND, message)
        .simple()
        .to_string()
}

fn resend_message(token: &str) -> Option<u64> {
    let (kind, message) = uuid::Uuid::parse_str(token).ok()?.as_u64_pair();
    (kind == RESEND).then_some(message)
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ResendAttachments {
    uploads: PendingUploads,
    prompt: String,
}

const MENU_RESEND: u64 = 2;

fn menu_token(press: u64) -> String {
    uuid::Uuid::from_u64_pair(MENU_RESEND, press)
        .simple()
        .to_string()
}

fn resends(token: &str) -> bool {
    uuid::Uuid::parse_str(token)
        .is_ok_and(|token| matches!(token.as_u64_pair().0, RESEND | MENU_RESEND))
}

fn resend_model(prompt: String, uploads: PendingUploads) -> Value {
    use crate::services::chat::input::input_payload::render_input_chunks;
    if uploads.is_empty() {
        return json!({"input":prompt});
    }
    let records: Vec<_> = uploads.iter().map(|file| file.history_record()).collect();
    json!({"input":render_input_chunks(&records, [], prompt.clone()),
        "resend":ResendAttachments { uploads, prompt }})
}

impl ResendAttachments {
    pub async fn prepare(self, pool: &PgPool, channel: ChannelId) -> Option<String> {
        use crate::services::chat::input::input_payload::{
            prepare_busy_uploads, render_input_chunks,
        };
        use crate::services::cluster::attachment_transfer::uploads::Upload;
        for upload in &self.uploads {
            if let Upload::Local(record) = upload {
                let (record, bytes) = record.strip_suffix(" bytes)")?.rsplit_once(" (")?;
                let root = super::settings::channel_upload_dir(channel)?;
                let (_, name) = record.split_once(&format!(" → {}/", root.display()))?;
                let path = root.join(name);
                if path.parent() != Some(root.as_path()) {
                    return None;
                }
                let file = tokio::fs::symlink_metadata(path).await.ok()?;
                if !file.is_file() || file.len() != bytes.parse::<u64>().ok()? {
                    return None;
                }
            }
        }
        let files = prepare_busy_uploads(channel, &self.uploads, Some(pool))
            .await
            .ok()?;
        Some(render_input_chunks(&files, [], self.prompt))
    }
}

pub async fn stored_prompt(
    data: &Data,
    channel: ChannelId,
    message: &poise::serenity_prelude::Message,
    prompt: String,
) -> Result<String, &'static str> {
    use super::input::dispatch::attachment::prepare_catch_up_uploads;
    if message.attachments.is_empty() {
        return Ok(prompt);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or(MISSING_FILES)?;
    let uploads = prepare_catch_up_uploads(&data.shared, &data.provider, message)
        .await
        .map_err(|_| MISSING_FILES)?;
    ResendAttachments { uploads, prompt }
        .prepare(pool, channel)
        .await
        .ok_or(MISSING_FILES)
}

pub async fn resend_pressed(
    data: &Data,
    press: u64,
    message: &poise::serenity_prelude::Message,
    user: u64,
    parent: Option<ChannelId>,
) -> &'static str {
    match resend_press(data, press, message, user, parent).await {
        Ok(true) => "다시 보냈어요.",
        Ok(false) => "다시 보내지 못했어요. 이 채널은 지금 글을 받지 않아요.",
        Err(error) => match error.downcast_ref::<Refusal>() {
            Some(reason) => reason.0,
            None => {
                tracing::warn!(%error, "menu resend unconfirmed");
                crate::services::chat::queue::retained_notice::UNCONFIRMED_NOTICE
            }
        },
    }
}

async fn resend_press(
    data: &Data,
    press: u64,
    message: &poise::serenity_prelude::Message,
    user: u64,
    parent: Option<ChannelId>,
) -> Result<bool, Error> {
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let http = bot_http::bot(&data.shared.http).ok_or("missing Discord client")?;
    let channel = ids::channel_id(message.channel_id);
    let Some(agent) = bound_agent(parent.unwrap_or(channel)) else {
        return Ok(false);
    };
    let (_, model) = original_input(&http, channel, message, Some(data)).await?;
    let token = menu_token(press);
    let card = json!({"version":"1.0","createSurface":{
    "surfaceId":NOTICE,"catalogId":super::a2ui::CATALOG,"oneShot":true,"dataModel":model,
    "components":[
        {"id":"root","component":"Button","child":"label","action":{"event":{"name":NOTICE}}},
        {"id":"label","component":"Text","text":"다시 보내기"}
    ]}});
    let mut surface = Surface::publication(&card)?;
    let provider = data.provider.as_str();
    let at = (channel.get(), parent.map(ChannelId::get), press);
    cards::publish(pool, &token, at, (&agent, provider), card).await?;
    cards::displayed(pool, &token, 0, View::Hidden).await?;
    let action = surface.activate(0, None)?;
    let trigger = Trigger {
        id: "",
        channel,
        message: press.into(),
        user,
        interaction: None,
        automatic: None,
    };
    let active = Active {
        token: &token,
        revision: 0,
        index: 0,
        parent: parent.unwrap_or(channel).get(),
        surface,
        request: None,
        late: None,
    };
    commit(pool, trigger, provider, active, "a2ui", action).await?;
    resume(pool, Some(&http), &token, &data.shared.http, |channel| {
        data.shared.delivery_ready(channel)
    })
    .await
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
                if let Ok(original) = super::http::human_original(&http, channel, message).await
                    && let Ok((preview, model)) =
                        original_input(&http, channel, &original, None).await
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
            "surfaceId":"resend","catalogId":super::a2ui::CATALOG,"oneShot":true,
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
    let rendered = surface.card(token, 0, Phase::Live);
    let fallback = rendered.is_err();
    let all = surface.unbounded(token, 0).map_err(PostError::Invalid)?;
    let controls = !all.controls.is_empty();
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
                    && let Ok(closed) = surface.card(token, 0, Phase::Disabled)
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

async fn eligible(cache: &RuntimeHttpCache, channel: ChannelId, input: u64) -> Option<ClaudeTurn> {
    let turn = cache.claude_turns.get(&channel)?.value().clone();
    let shared = turn.shared.upgrade()?;
    let mailbox = shared.observed_mailbox(channel).await.ok()?;
    let queue = mailbox.unwrap_or_default();
    let active = queue.active_user_message_id.map(MessageId::get);
    let last = shared.last_message_ids.get(&channel).map(|id| *id);
    let model = turn.model.as_deref();
    let done = turn.cancel.is_completion_cleanup() && turn.cancel.cancel_source_kind().is_none();
    if turn.input != input
        || turn.cancel.cancelled.load(Ordering::Acquire) && !done
        || queue.queued_message
        || queue.queue_depth() > 0
        || active.is_some_and(|id| id != input)
        || last.is_some_and(|id| id > input)
        || model.is_some_and(|m| canonical_known_model(&ProviderKind::Claude, m).is_none())
    {
        return None;
    }
    Some(turn)
}

pub async fn auto_continue(
    cache: &RuntimeHttpCache,
    (channel, input, message, notice): (ChannelId, u64, u64, String),
) -> Option<()> {
    eligible(cache, channel, input).await?;
    if claude_account_changed(channel.get()).await != Some(true) {
        return None;
    }
    let _handoff = crate::services::chat::session_transition::continuation_handoff(channel).await;
    let turn = eligible(cache, channel, input).await?;
    let shared = turn.shared.upgrade()?;
    let t = Trigger {
        id: "a2c:continue",
        channel,
        message: message.into(),
        user: turn.user,
        interaction: None,
        automatic: Some((input, turn.session, notice)),
    };
    let pool = shared.pg_pool.clone()?;
    let token = accept(&pool, t, "claude", None, bound)
        .await
        .inspect_err(|error| tracing::warn!(%error, "automatic continuation unavailable"))
        .ok()??;
    let http = bot_http::bot(&shared.http);
    tokio::spawn(async move {
        resume(&pool, http.as_deref(), &token, &shared.http, |channel| {
            shared.delivery_ready(channel)
        })
        .await
    });
    Some(())
}

struct Trigger<'a> {
    id: &'a str,
    channel: ChannelId,
    message: MessageId,
    user: u64,
    interaction: Option<&'a ComponentInteraction>,
    automatic: Option<(u64, String, String)>,
}

impl<'a> From<&'a ComponentInteraction> for Trigger<'a> {
    fn from(i: &'a ComponentInteraction) -> Self {
        Self {
            id: &i.data.custom_id,
            channel: ids::channel_id(i.channel_id),
            message: ids::message_id(i.message.id),
            user: i.user.id.get(),
            interaction: Some(i),
            automatic: None,
        }
    }
}

struct Active<'a> {
    token: &'a str,
    revision: i64,
    index: usize,
    parent: u64,
    surface: Surface,
    request: Option<&'a str>,
    late: Option<String>,
}

fn late(asked_at: DateTime<Utc>, question: Option<&str>) -> Option<String> {
    let old = Utc::now() - asked_at > chrono::Duration::days(1);
    old.then(|| {
        let at = asked_at
            .with_timezone(&chrono::Local)
            .format("%-m월 %-d일 %H:%M");
        match question {
            Some(question) => format!("{at}에 올린 질문에 대한 답이에요.\n> {question}"),
            None => format!("{at}에 올린 카드에 대한 답이에요."),
        }
    })
}

async fn load<'a>(
    pool: &PgPool,
    t: &Trigger<'a>,
    prefix: &str,
    provider: &str,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<Active<'a>>, Error> {
    let fields: Vec<_> = t.id.split(':').collect();
    let [kind, token, rev, index] = fields.as_slice() else {
        return Ok(None);
    };
    if *kind != prefix || token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let (Ok(revision), Ok(index)) = (rev.parse::<i64>(), index.parse()) else {
        return Ok(None);
    };
    if resend_message(token).is_some() && prefix == "a2c" {
        let at = (
            i64::try_from(t.channel.get())?,
            i64::try_from(t.message.get())?,
        );
        cards::renew_notice(pool, token, revision, at, provider, NOTICE).await?;
    }
    let row = sqlx::query_as::<_, (String, i64, Value, DateTime<Utc>, Option<String>)>(
        "SELECT agent_id,COALESCE(parent_channel_id,channel_id),snapshot,created_at,question
        FROM discord_chat_cards WHERE card_token=$1 AND revision=$2 AND status='active'
        AND channel_id=$3 AND card_message_id=$4 AND provider=$5
        AND (answerable_until IS NULL OR answerable_until>now())
        AND expires_at>now() AND delivery_state IN ('idle','confirmed')",
    )
    .bind(token)
    .bind(revision)
    .bind(i64::try_from(t.channel.get())?)
    .bind(i64::try_from(t.message.get())?)
    .bind(provider)
    .fetch_optional(pool)
    .await?;
    let Some((_, parent, snapshot, asked_at, question)) =
        row.filter(|(agent, parent, ..)| enabled(*parent as u64, agent))
    else {
        return Ok(None);
    };
    let surface = Surface::publication(&snapshot)?;
    let question = auto::quoted(token, &surface, question.as_deref());
    Ok(Some(Active {
        token,
        revision,
        index,
        parent: parent as u64,
        late: late(asked_at, question),
        surface,
        request: None,
    }))
}

fn continuation_token(message: u64) -> String {
    format!("{message:032x}")
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Refusal(&'static str);

async fn original_input(
    http: &Http,
    channel: ChannelId,
    original: &poise::serenity_prelude::Message,
    on_press: Option<&Data>,
) -> Result<(String, Value), Refusal> {
    use super::input::dispatch::attachment::prepare_catch_up_uploads;
    use super::input::input_payload::render_input_chunks;
    use super::input::receive::{build_reply_context, forwarded_message};
    let forwarded = forwarded_message(original);
    let original = forwarded.as_deref().unwrap_or(original);
    if original.attachments.is_empty() && original.content.trim().is_empty() {
        return Err(Refusal(super::http::MISSING_ORIGINAL));
    }
    let mut excerpt = crate::services::chat::queue::retained_notice::excerpt(&original.content);
    let uploads = if original.attachments.is_empty() {
        Vec::new()
    } else if let Some(data) = on_press {
        prepare_catch_up_uploads(&data.shared, &data.provider, original)
            .await
            .map_err(|_| Refusal(MISSING_FILES))?
    } else {
        if excerpt.is_empty() {
            excerpt = "첨부 파일".into();
        }
        return Ok((excerpt, json!({})));
    };
    let context = build_reply_context(http, channel, original).await;
    let prompt = render_input_chunks(&[], context, original.content.clone());
    Ok((excerpt, resend_model(prompt, uploads)))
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

async fn accept<'a>(
    pool: &PgPool,
    trigger: impl Into<Trigger<'a>>,
    provider: &str,
    source: Option<(&Arc<Http>, &Data)>,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<String>, Error> {
    let mut t: Trigger<'_> = trigger.into();
    let i = t.interaction;
    let kind = i.map_or(&Kind::Button, |i| &i.data.kind);
    let values = match kind {
        Kind::Button | Kind::Unknown(26) => None,
        Kind::StringSelect { values } => Some(values.as_slice()),
        _ => return Ok(None),
    };
    let custom;
    let resend =
        t.id.strip_prefix(RESEND_ID)
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| crate::domain::human_input::is_real_discord_message_id_value(*id));
    if matches!(kind, Kind::Button)
        && (resend.is_some() || t.id == "a2c:continue" && provider == "claude")
    {
        let logical = crate::services::chat::outbound::channel::interaction_binding(
            t.channel,
            i.and_then(|i| i.channel.as_ref()),
        );
        let parent = match (logical, resend, source) {
            (None, Some(_), Some((http, _))) => {
                session_runtime::checked_thread_parent(&turn_io(http), t.channel)
                    .await
                    .map_err(|_| Refusal("이 채널의 권한을 확인할 수 없어요."))?
            }
            _ => logical.filter(|id| *id != t.channel),
        };
        let Some(agent) = bound_agent(parent.unwrap_or(t.channel)) else {
            return Ok(None);
        };
        if resend.is_some() && !i.is_some_and(|i| may_resend(i, parent.is_some())) {
            return Err(Refusal("여기에 글을 보낼 권한이 없어요.").into());
        }
        let message = t.message.get();
        let (token, surface, label) = match resend {
            Some(id) => (resend_token(id), NOTICE, "다시 보내기"),
            None => (continuation_token(message), "continue", "이어서 하기"),
        };
        let card = json!({"version":"1.0","createSurface":{"surfaceId":surface,"catalogId":super::a2ui::CATALOG,"oneShot":true,
            "components":[{"id":"root","component":"Button","child":"label","action":{"event":{"name":surface}}},
                {"id":"label","component":"Text","text":label}]}});
        let at = (t.channel.get(), parent.map(ChannelId::get), message);
        cards::publish(pool, &token, at, (&agent, provider), card).await?;
        custom = format!("a2c:{token}:0:0");
        t.id = &custom;
    }
    let Some(mut card) = load(pool, &t, "a2c", provider, enabled).await? else {
        return Ok(None);
    };
    if let Some(message) = resend_message(card.token) {
        if !i.is_some_and(|i| may_resend(i, card.parent != t.channel.get())) {
            if card.surface.id() == NOTICE {
                return Err(Refusal("여기에 글을 보낼 권한이 없어요.").into());
            }
            return Ok(None);
        }
        if card.surface.id() == NOTICE || card.surface.model()["input"].is_null() {
            if !crate::domain::human_input::is_real_discord_message_id_value(message) {
                return Ok(None);
            }
            let (http, data) = source.ok_or("missing Discord client")?;
            let original = super::http::human_original(http, t.channel, message)
                .await
                .map_err(Refusal)?;
            if !allowed(data, &original.author).await {
                return Err(Refusal(super::http::UNAUTHORIZED_ORIGINAL).into());
            }
            let (_, model) = original_input(http, t.channel, &original, Some(data)).await?;
            card.surface
                .apply(&json!({"version":"1.0","updateDataModel":{
                "surfaceId":card.surface.id(),"value":model}}))?;
        }
    }
    let Ok(action) = card.surface.activate(card.index, values) else {
        return Ok(None);
    };
    commit(pool, t, provider, card, "a2ui", action).await
}

async fn commit(
    pool: &PgPool,
    t: Trigger<'_>,
    provider: &str,
    card: Active<'_>,
    origin: &str,
    (action, close): (Option<Value>, bool),
) -> Result<Option<String>, Error> {
    let (token, surface) = (card.token, card.surface);
    let user = i64::try_from(t.user)?;
    let channel = i64::try_from(t.channel.get())?;
    let payload = if let Some(action) = action {
        let late = |text: String| match &card.late {
            Some(note) => format!("{note}\n\n{text}"),
            None => text,
        };
        let text = if resends(token) {
            surface.model()["input"]
                .as_str()
                .ok_or("missing card input")?
                .to_owned()
        } else if token == continuation_token(t.message.get()) {
            "이어서 진행해 주세요.".to_owned()
        } else if token == auto::token(t.message.get()) {
            let answer = surface.model()["answers"][card.index].as_str();
            late(answer.ok_or("missing answer")?.to_owned())
        } else {
            late(action.to_string())
        };
        let mut payload = json!({
            "origin_id":format!("{origin}:{token}:r{}:{}",card.revision+1,card.index),
            "text":text,"channel_id":channel.to_string(),"provider":provider,
            "author_discord_user_id":user.to_string(),"source":"a2ui_card","oneShot":close
        });
        if let Some((input, key, notice)) = t.automatic {
            payload["auto_continue"] = json!(key);
            payload["input_id"] = json!(input);
            payload["notice"] = json!(notice);
        }
        if resends(token) && !surface.model()["resend"].is_null() {
            payload["resend"] = surface.model()["resend"].clone();
        }
        Some(payload)
    } else {
        None
    };
    let at = (channel, t.message.get() as i64, user);
    let snapshot = surface.snapshot();
    let from = (card.revision, card.request);
    let won = cards::press(pool, token, at, provider, from, snapshot, payload).await?;
    Ok(won.then(|| token.to_owned()))
}

#[derive(sqlx::FromRow)]
struct Card {
    automatic: bool,
    restored_notice: Option<String>,
    agent_id: String,
    channel_id: i64,
    card_message_id: i64,
    revision: i64,
    displayed_revision: i64,
    snapshot: Value,
    closed: bool,
    pending: Option<Value>,
    delivery_state: String,
    pressed: i32,
    refused: Option<String>,
    app: bool,
    discord_view: String,
}

async fn resume(
    pool: &PgPool,
    http: Option<&Http>,
    token: &str,
    cache: &RuntimeHttpCache,
    delivery_ready: impl Fn(ChannelId) -> bool,
) -> Result<bool, Error> {
    let read = || {
        sqlx::query_as::<_, Card>("SELECT agent_id,channel_id,card_message_id,revision,displayed_revision,snapshot,
        status='closed' AS closed,CASE WHEN delivery_state='pending' THEN pending_payload END AS pending,
        delivery_state,COALESCE(split_part(pending_origin,':',4),'0')::int AS pressed,
        pending_payload->>'refused' AS refused, COALESCE(pending_payload ? 'auto_continue',false) AS automatic,
        pending_payload->>'restored_notice' AS restored_notice,kind IS NOT NULL AS app,discord_view
        FROM discord_chat_cards WHERE card_token=$1 AND (delivery_state='pending' OR displayed_revision<revision) AND expires_at>now()")
        .bind(token).fetch_optional(pool)
    };
    let Some(mut card) = read().await? else {
        return Ok(true);
    };
    let edit = async |card: &Card| {
        if let Some(http) = http
            && card.displayed_revision < card.revision
            && let Err(error) = project(pool, http, token, card, cache).await
        {
            tracing::warn!(%error,"card edit deferred");
        }
    };
    if let Some(body) = card.pending.take() {
        let channel = ChannelId::new(card.channel_id as u64);
        if !delivery_ready(channel) {
            edit(&card).await;
            return Ok(true);
        }
        let stale = if let Some(id) = body["input_id"].as_u64() {
            eligible(cache, channel, id).await.is_none()
        } else {
            false
        };
        if !delivery_ready(channel) {
            edit(&card).await;
            return Ok(true);
        }
        if stale {
            let origin = body["origin_id"].as_str();
            cards::settle(pool, origin, "pending", "idle", false, Some(json!({}))).await?;
        } else {
            let agent = encode_path_segment(&card.agent_id);
            let path = format!("/api/agents/{agent}/turn/deliver");
            let post = super::local_api::post_card_input(&path, &body);
            let sent = async {
                let response = post.await?;
                let status = response.status().as_u16();
                let result: Value = response.json().await?;
                if result["remote"] != true {
                    for previous in ["pending", "unknown"] {
                        settle(pool, &body, status, &result, previous).await?;
                    }
                }
                Ok::<_, Error>(())
            };
            let (sent, ()) = tokio::join!(sent, edit(&card));
            sent?;
        }
        let Some(current) = read().await?.filter(|c| c.revision == card.revision) else {
            return Ok(true);
        };
        if current.pending.is_some() {
            return Err("card delivery pending".into());
        }
        card = current;
    }
    edit(&card).await;
    if card.delivery_state == "unknown" {
        return Err("card delivery unconfirmed".into());
    }
    Ok(card.refused.is_none())
}

pub use crate::db::chat_cards::claim_pending;

pub async fn settle(
    pool: &PgPool,
    body: &Value,
    status: u16,
    result: &Value,
    previous: &str,
) -> Result<(), Error> {
    let rejected = matches!(status, 400 | 403 | 404 | 422);

    let (state, refused) = match result["delivery"].as_str().or(result["error"].as_str()) {
        Some("started" | "queued" | "injected") => ("confirmed", None),
        Some("unconfirmed" | "admission_unknown") => ("unknown", None),
        Some("attachment_unavailable") => ("idle", Some(MISSING_FILES)),
        Some("author_not_allowed") => {
            ("idle", Some("보내지 못함: 여기에 글을 보낼 권한이 없어요."))
        }
        _ if rejected => ("idle", Some("보내지 못함: 이 채널은 글을 받지 않아요.")),
        _ => return Err("card delivery pending".into()),
    };
    let closed = state == "confirmed" && body["oneShot"] == true;
    let refusal = refused.map(|reason| json!({"refused":reason}));
    let origin = body["origin_id"].as_str();
    cards::settle(pool, origin, previous, state, closed, refusal).await?;
    Ok(())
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
    let Ok(rendered) = surface.card(token, card.revision, phase) else {
        return Ok(cards::displayed(pool, token, shown, View::Hidden).await?);
    };
    let mut body = json!(rendered.message);
    if token == auto::token(card.card_message_id as u64) {
        let message = adk_runtime::services::discord_http::admitted(http.get_message(
            poise::serenity_prelude::ChannelId::new(card.channel_id as u64),
            poise::serenity_prelude::MessageId::new(card.card_message_id as u64),
        ))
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
        body = if card.closed || card.delivery_state != "idle" {
            json!({"components":[]})
        } else {
            json!({"components":body["components"][0]["components"]})
        };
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
    let id = ChannelId::new(card.channel_id as u64);
    let message = MessageId::new(card.card_message_id as u64);
    let activity = pg_wakeup::subscribe_thread(pool, id.get());
    let view = match dispatch_channel_edit(http, id, message, body).await {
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

pub fn recover(shared: &Arc<SharedData>, registry: &Arc<HealthRegistry>) {
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tick.tick().await;
            let (Some(s), Some(r)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            let Some(pool) = &s.pg_pool else { break };
            let http = bot_http::bot(&s.http);
            if let Err(error) = cards::expire_answers(pool, s.provider.as_str()).await {
                tracing::warn!(%error,"answer expiration deferred");
            }
            if let Err(error) = cards::app::reconcile(pool, s.provider.as_str()).await {
                tracing::warn!(%error,"card delivery check deferred");
            }
            let rows = sqlx::query_as::<_, (String, i64)>(
                "SELECT card_token,COALESCE(parent_channel_id,channel_id)
                FROM discord_chat_cards WHERE provider=$1 AND expires_at>now()
                AND (delivery_state='pending' OR displayed_revision<revision)",
            )
            .bind(s.provider.as_str())
            .fetch_all(pool)
            .await;
            let Ok(rows) = rows else {
                tracing::warn!("card recovery query failed");
                continue;
            };
            if !s.http.archived_cards.is_empty() {
                let pending: std::collections::HashSet<_> =
                    rows.iter().map(|(token, ..)| token).collect();
                s.http
                    .archived_cards
                    .retain(|token, _| pending.contains(token));
            }
            for (token, parent) in rows {
                let id = ChannelId::new(parent as u64);
                if channel_has_agent_binding(id, None)
                    && r.shared_for_provider_on_channel(&s.provider, id)
                        .await
                        .is_some_and(|bot| Arc::ptr_eq(&s, &bot))
                    && let Err(error) = resume(pool, http.as_deref(), &token, &s.http, |channel| {
                        s.delivery_ready(channel)
                    })
                    .await
                {
                    tracing::warn!(%error,"card recovery deferred");
                }
            }
        }
    });
}

async fn allowed(data: &Data, user: &User) -> bool {
    let id = user.id.get();
    !user.bot && data.shared.settings.read().await.allows_human_input(id)
}

fn bound(id: u64, agent: &str) -> bool {
    bound_agent(id.into()).as_deref() == Some(agent)
}

struct Form {
    data: Value,
    close: bool,
    numbers: Vec<String>,
    selections: serde_json::Map<String, Value>,
}

fn form(
    surface: &Surface,
    token: &str,
    revision: i64,
    id: &str,
) -> Result<Option<Form>, SurfaceError> {
    let mut rendered = surface.unbounded(token, revision)?;
    let Some(Control::Modal {
        mut data,
        close,
        numbers,
        selections,
        ready: true,
    }) = rendered.controls.remove(id)
    else {
        return Ok(None);
    };
    data["custom_id"] = json!(id);
    Ok(Some(Form {
        data,
        close,
        numbers,
        selections,
    }))
}

async fn open_form(i: &ComponentInteraction, data: &Data) -> Result<Option<Value>, Error> {
    if !matches!(i.data.kind, Kind::Button) || !allowed(data, &i.user).await {
        return Ok(None);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let t = Trigger::from(i);
    let provider = &data.provider;
    let Some(card) = load(pool, &t, "a2m", provider.as_str(), bound).await? else {
        return Ok(None);
    };
    if card
        .surface
        .card(card.token, card.revision, Phase::Live)
        .is_err()
    {
        return Ok(None);
    }
    Ok(form(&card.surface, card.token, card.revision, t.id)?
        .map(|form| json!({"type":9,"data":form.data})))
}

fn fill(form: Form, mut values: serde_json::Map<String, Value>) -> Option<(Option<Value>, bool)> {
    let fields = form.data["components"].as_array()?;
    if fields.len() != values.len() || values.values().any(|value| !value.is_string()) {
        return None;
    }
    for row in fields {
        let field = &row["components"][0];
        let id = field["custom_id"].as_str()?;
        let value = values.get_mut(id)?;
        if value.as_str()?.encode_utf16().count() > 4000 || field["required"] == true && value == ""
        {
            return None;
        }
        if form.numbers.iter().any(|n| n == id) {
            let raw = value.as_str().unwrap_or_default().trim();
            *value = if raw.is_empty() && field["required"] != true {
                Value::Null
            } else {
                modal_number(raw)?
            };
        }
    }
    values.extend(form.selections);
    Some((Some(Value::Object(values)), form.close))
}

fn modal_number(value: &str) -> Option<Value> {
    use std::sync::LazyLock;
    static NUMBER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\A-?(?:(?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)(?:\.[0-9]+)?|\.[0-9]+)\z")
            .expect("valid decimal format")
    });
    if !NUMBER.is_match(value) {
        return None;
    }
    let value = value.replace(',', "");
    value
        .parse::<i64>()
        .map(|n| json!(n))
        .ok()
        .or_else(|| value.parse::<u64>().map(|n| json!(n)).ok())
        .or_else(|| {
            value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(|n| json!(n))
        })
}

async fn submit(http: &Http, m: &ModalInteraction, data: &Data) -> Result<bool, Error> {
    if !allowed(data, &m.user).await {
        return Ok(false);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let provider = data.provider.as_str();
    let Some(message) = &m.message else {
        return Ok(false);
    };
    let t = Trigger {
        id: &m.data.custom_id,
        channel: ids::channel_id(m.channel_id),
        message: ids::message_id(message.id),
        user: m.user.id.get(),
        interaction: None,
        automatic: None,
    };
    let Some(card) = load(pool, &t, "a2m", provider, bound).await? else {
        return Ok(false);
    };
    let Some(form) = form(&card.surface, card.token, card.revision, t.id)? else {
        return Ok(false);
    };
    let mut values = serde_json::Map::new();
    for row in &m.data.components {
        let [ActionRowComponent::InputText(input)] = row.components.as_slice() else {
            return Ok(false);
        };
        let value = input.value.as_deref().unwrap_or_default();
        if value.encode_utf16().count() > 4000
            || values
                .insert(input.custom_id.clone(), json!(value))
                .is_some()
        {
            return Ok(false);
        }
    }
    let Some(action) = fill(form, values) else {
        return Ok(false);
    };
    let Some(token) = commit(pool, t, provider, card, "a2ui-modal", action).await? else {
        return Ok(false);
    };
    resume(pool, Some(http), &token, &data.shared.http, |channel| {
        data.shared.delivery_ready(channel)
    })
    .await
}

pub(super) async fn modal_submit(
    ctx: &Context,
    m: &ModalInteraction,
    data: &Data,
) -> Result<(), Error> {
    if !m.data.custom_id.starts_with("a2m:") {
        return Ok(());
    }
    m.defer_ephemeral(ctx).await?;
    let answer = match submit(&ctx.http, m, data).await {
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
    resume(pool, Some(http), &token, &data.shared.http, |channel| {
        data.shared.delivery_ready(channel)
    })
    .await
}

pub(super) async fn component(
    ctx: &Context,
    i: &ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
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
    i.defer_ephemeral(ctx).await?;
    let answer = match select(&ctx.http, i, data).await {
        Ok(true) => super::decisions::discussion::RECORDED,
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
    i.edit_response(ctx, text_reply::edit().content(answer))
        .await?;
    Ok(true)
}
