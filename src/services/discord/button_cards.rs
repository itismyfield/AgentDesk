use super::ids;
use crate::db::chat_cards as cards;
use crate::domain::ids::{ChannelId, MessageId};
use crate::services::chat::a2ui::{Control, Phase, RenderedSurface, Surface, SurfaceError};
use crate::services::chat::outbound::bot_http;
use axum::http::StatusCode as Code;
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
    http::{dispatch_channel_card, dispatch_channel_edit},
    session_runtime,
    status::HealthRegistry,
};
use crate::domain::provider::ProviderKind;
use crate::services::{
    channel_roles::config_projection::{
        binding_provider, channel_has_agent_binding, find_channel_binding,
    },
    session_forwarding::encode_path_segment,
};

#[cfg(any(test, all(unix, feature = "test-support")))]
#[path = "button_cards/fixtures.rs"]
pub mod fixtures;
#[cfg(test)]
#[path = "button_cards/tests.rs"]
mod tests;

fn binding(id: ChannelId) -> Option<(String, ProviderKind)> {
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, key, ch) = find_channel_binding(&cfg, id, None)?;
    Some((agent.id.clone(), binding_provider(agent, key, ch)?))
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
                session_runtime::checked_thread_parent(&(&http).into(), id).await
        {
            return Some(parent);
        }
    }
    None
}

#[derive(Debug)]
pub enum PostError {
    Invalid(SurfaceError),
    Status(Code),
}

impl From<Code> for PostError {
    fn from(value: Code) -> Self {
        Self::Status(value)
    }
}

async fn post_charts(
    http: &Http,
    id: ChannelId,
    rendered: &RenderedSurface,
) -> Result<poise::serenity_prelude::Message, Code> {
    use poise::serenity_prelude as discord;
    use reqwest::multipart::{Form, Part};
    let mut body = json!(rendered.message);
    let mut files = Vec::new();
    let mut form = Form::new();
    for (i, chart) in rendered.charts.iter().enumerate() {
        let filename = format!("chart-{i}.png");
        files.push(json!({"id":i,"filename":filename}));
        let file = Part::bytes(chart.png().map_err(|_| Code::INTERNAL_SERVER_ERROR)?)
            .file_name(filename)
            .mime_str("image/png")
            .map_err(|_| Code::INTERNAL_SERVER_ERROR)?;
        form = form.part(format!("files[{i}]"), file);
    }
    body["attachments"] = json!(files);
    let base = http
        .proxy
        .as_deref()
        .unwrap_or("https://discord.com")
        .trim_end_matches('/');
    let route = discord::http::Route::ChannelMessages {
        channel_id: ids::sdk_channel(id),
    }
    .path();
    let post = reqwest::Client::builder()
        .timeout(adk_runtime::services::discord_http::REQUEST_LIMIT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Code::BAD_GATEWAY)?
        .post(route.replacen("https://discord.com", base, 1))
        .header(reqwest::header::AUTHORIZATION, http.token())
        .header(reqwest::header::USER_AGENT, discord::USER_AGENT)
        .multipart(form.text("payload_json", body.to_string()));
    adk_runtime::services::discord_http::rest_admission::admitted("post", post.send())
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Code::BAD_GATEWAY)?
        .json()
        .await
        .map_err(|_| Code::BAD_GATEWAY)
}

pub async fn post(
    registry: &HealthRegistry,
    pool: &PgPool,
    id: ChannelId,
    card: &Value,
) -> Result<Value, PostError> {
    let parent = logical(registry, id).await.ok_or(Code::FORBIDDEN)?;
    let (agent, provider) = binding(parent).ok_or(Code::FORBIDDEN)?;
    let http = registry
        .shared_for_provider_on_channel(&provider, parent)
        .await
        .and_then(|s| bot_http::bot(&s.http))
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    let target = (agent.as_str(), provider.as_str());
    let result = publish(pool, &http, (id, parent), target, card).await;
    if let Err(error) = &result {
        let reason = match error {
            PostError::Invalid(_) => "invalid_card",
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
    (id, parent): (ChannelId, ChannelId),
    (agent, provider): (&str, &str),
    card: &Value,
) -> Result<Value, PostError> {
    let surface = Surface::publication(card).map_err(PostError::Invalid)?;
    let token = uuid::Uuid::new_v4().simple().to_string();
    let mut ids = Vec::new();
    let send = async |body: Value| {
        dispatch_channel_card(http, id, &body)
            .await
            .map_err(|_| Code::BAD_GATEWAY)
    };
    let rendered = surface.card(&token, 0, Phase::Live);
    let fallback = rendered.is_err();
    let mut controls = false;
    match rendered {
        Ok(rendered) => {
            controls = !rendered.controls.is_empty();
            let message = if rendered.charts.is_empty() {
                send(json!(rendered.message)).await?
            } else {
                post_charts(http, id, &rendered).await?
            };
            if controls {
                let parent = (parent != id).then_some(parent.get());
                let at = (id.get(), parent, message.id.get());
                let inserted =
                    cards::publish(pool, &token, at, (agent, provider), surface.snapshot());
                if !matches!(inserted.await, Ok(true)) {
                    if let Ok(closed) = surface.card(&token, 0, Phase::Disabled) {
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
            }
            ids.push(message.id.to_string());
        }
        Err(_) => {
            for content in surface.fallback().map_err(PostError::Invalid)? {
                let body = json!({"content":content,"allowed_mentions":{"parse":[]}});
                ids.push(send(body).await?.id.to_string());
            }
            if ids.is_empty() {
                return Err(Code::BAD_REQUEST.into());
            }
        }
    }
    tracing::info!(
        channel = id.get(),
        parent = parent.get(),
        agent,
        provider,
        message_ids = ?ids,
        fallback,
        controls,
        "card posted"
    );
    Ok(json!({"ok":true,"message_ids":ids,"fallback":fallback}))
}

struct Trigger<'a> {
    id: &'a str,
    channel: ChannelId,
    message: MessageId,
    user: &'a User,
}

impl<'a> From<&'a ComponentInteraction> for Trigger<'a> {
    fn from(i: &'a ComponentInteraction) -> Self {
        Self {
            id: &i.data.custom_id,
            channel: ids::channel_id(i.channel_id),
            message: ids::message_id(i.message.id),
            user: &i.user,
        }
    }
}

struct Active<'a> {
    token: &'a str,
    revision: i64,
    index: usize,
    surface: Surface,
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
    let row = sqlx::query_as::<_, (String, i64, Value)>(
        "SELECT agent_id,COALESCE(parent_channel_id,channel_id),snapshot
        FROM discord_chat_cards WHERE card_token=$1 AND revision=$2 AND status='active'
        AND channel_id=$3 AND card_message_id=$4 AND provider=$5 AND displayed_revision=revision
        AND expires_at>now() AND delivery_state IN ('idle','confirmed')",
    )
    .bind(token)
    .bind(revision)
    .bind(i64::try_from(t.channel.get())?)
    .bind(i64::try_from(t.message.get())?)
    .bind(provider)
    .fetch_optional(pool)
    .await?;
    let Some((_, _, snapshot)) = row.filter(|(agent, parent, _)| enabled(*parent as u64, agent))
    else {
        return Ok(None);
    };
    Ok(Some(Active {
        token,
        revision,
        index,
        surface: Surface::publication(&snapshot)?,
    }))
}

fn continuation_token(message: u64) -> String {
    format!("{message:032x}")
}

async fn accept(
    pool: &PgPool,
    i: &ComponentInteraction,
    provider: &str,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<String>, Error> {
    accept_with_input(pool, i, provider, enabled, None).await
}

async fn accept_with_input(
    pool: &PgPool,
    i: &ComponentInteraction,
    provider: &str,
    enabled: impl FnOnce(u64, &str) -> bool,
    resend: Option<(String, String)>,
) -> Result<Option<String>, Error> {
    let values = match &i.data.kind {
        Kind::Button | Kind::Unknown(26) => None,
        Kind::StringSelect { values } => Some(values.as_slice()),
        _ => return Ok(None),
    };
    let custom;
    let mut t = Trigger::from(i);
    if (resend.is_some() || t.id == "a2c:continue" && provider == "claude")
        && matches!(i.data.kind, Kind::Button)
    {
        let parent = crate::services::chat::outbound::channel::interaction_binding(
            t.channel,
            i.channel.as_ref(),
        )
        .filter(|id| *id != t.channel);
        let Some((agent, _)) =
            binding(parent.unwrap_or(t.channel)).filter(|(_, p)| p.as_str() == provider)
        else {
            return Ok(None);
        };
        let token = continuation_token(t.message.get());
        let card = if let Some((body, _)) = &resend {
            json!({"version":"1.0","createSurface":{"surfaceId":"resend","catalogId":super::a2ui::CATALOG,"oneShot":true,
"components":[{"id":"root","component":"Column","children":["text","send"]},
{"id":"text","component":"Text","text":body},
{"id":"send","component":"Button","child":"label","action":{"event":{"name":"resend"}}},
{"id":"label","component":"Text","text":"다시 보내기"}]}})
        } else {
            json!({"version":"1.0","createSurface":{"surfaceId":"continue","catalogId":super::a2ui::CATALOG,"oneShot":true,
            "components":[{"id":"root","component":"Button","child":"label","action":{"event":{"name":"continue"}}},
                {"id":"label","component":"Text","text":"이어서 하기"}]}})
        };
        let at = (t.channel.get(), parent.map(|p| p.get()), t.message.get());
        cards::publish(pool, &token, at, (&agent, provider), card).await?;
        custom = format!("a2c:{token}:0:0");
        t.id = &custom;
    }
    let Some(mut card) = load(pool, &t, "a2c", provider, enabled).await? else {
        return Ok(None);
    };
    if card.token == continuation_token(t.message.get())
        && card.surface.snapshot()["createSurface"]["surfaceId"] == "resend"
        && resend.is_none()
    {
        return Ok(None);
    }
    let Ok(action) = card.surface.activate(card.index, values) else {
        return Ok(None);
    };
    Ok(commit(
        pool,
        t,
        provider,
        card,
        ("a2ui", resend.map(|(_, text)| text)),
        action,
    )
    .await?
    .map(str::to_owned))
}

async fn commit<'a>(
    pool: &PgPool,
    t: Trigger<'a>,
    provider: &str,
    card: Active<'a>,
    (origin, input): (&str, Option<String>),
    (action, close): (Option<Value>, bool),
) -> Result<Option<&'a str>, Error> {
    let Active {
        token,
        revision,
        index,
        surface,
    } = card;
    let user = i64::try_from(t.user.id.get())?;
    let channel = i64::try_from(t.channel.get())?;
    let payload = action.map(|action| {
        let text = if let Some(input) = input {
            input
        } else if token == continuation_token(t.message.get()) {
            "이어서 진행해 주세요.".to_owned()
        } else {
            action.to_string()
        };
        json!({
            "origin_id":format!("{origin}:{token}:r{}:{index}",revision+1),
            "text":text,"channel_id":channel.to_string(),"provider":provider,
            "author_discord_user_id":user.to_string(),"source":"a2ui_card","oneShot":close
        })
    });
    let at = (channel, t.message.get() as i64, user);
    let snapshot = surface.snapshot();
    let won = cards::press(pool, token, at, provider, revision, snapshot, payload).await?;
    Ok(won.then_some(token))
}

#[derive(sqlx::FromRow)]
struct Card {
    agent_id: String,
    channel_id: i64,
    card_message_id: i64,
    revision: i64,
    snapshot: Value,
    closed: bool,
    pending: Option<Value>,
    delivery_state: String,
    pressed: i32,
    refused: Option<String>,
}

async fn resume(pool: &PgPool, http: &Http, token: &str) -> Result<bool, Error> {
    let read = || {
        sqlx::query_as::<_, Card>("SELECT agent_id,channel_id,card_message_id,revision,snapshot,
        status='closed' AS closed,CASE WHEN delivery_state='pending' THEN pending_payload END AS pending,
        delivery_state,COALESCE(split_part(pending_origin,':',4),'0')::int AS pressed,
        pending_payload->>'refused' AS refused
        FROM discord_chat_cards WHERE card_token=$1 AND displayed_revision<revision AND expires_at>now()")
        .bind(token).fetch_optional(pool)
    };
    let Some(mut card) = read().await? else {
        return Ok(true);
    };
    let edit = async |card: &Card| {
        if let Err(error) = project(pool, http, token, card).await {
            tracing::warn!(%error,"card edit deferred");
        }
    };
    if let Some(body) = card.pending.take() {
        let agent = encode_path_segment(&card.agent_id);
        let path = format!("/api/agents/{agent}/turn/deliver");
        let post = super::local_api::post_card_input(&path, &body);
        let (response, ()) = tokio::join!(post, edit(&card));
        let response = response?;
        let status = response.status().as_u16();
        let result: Value = response.json().await?;
        if result["remote"] != true {
            settle(pool, &body, status, &result, "pending").await?;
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
        Some("author_not_allowed") => ("idle", Some("보내지 못함: 입력 권한이 없습니다")),
        _ if rejected => ("idle", Some("보내지 못함: 입력을 받지 않는 채널입니다")),
        _ => return Err("card delivery pending".into()),
    };
    let closed = state == "confirmed" && body["oneShot"] == true;
    let refusal = refused.map(|reason| json!({"refused":reason}));
    let origin = body["origin_id"].as_str();
    cards::settle(pool, origin, previous, state, closed, refusal).await?;
    Ok(())
}

async fn project(pool: &PgPool, http: &Http, token: &str, card: &Card) -> Result<(), Error> {
    let surface = Surface::publication(&card.snapshot)?;
    let done = card.delivery_state != "pending";
    let phase = match (card.delivery_state.as_str(), &card.refused) {
        ("pending", _) => Phase::Pressed("보내는 중", card.pressed as usize),
        ("unknown", _) => Phase::Pressed("전달을 확인하지 못함", card.pressed as usize),
        _ if card.closed => Phase::Pressed("보냄", card.pressed as usize),
        (_, Some(reason)) => Phase::Refused(reason),
        _ => Phase::Live,
    };
    let mut body = json!(surface.card(token, card.revision, phase)?.message);
    if token == continuation_token(card.card_message_id as u64)
        && card.snapshot["createSurface"]["surfaceId"] == "continue"
    {
        body = json!({"components":[body["components"][0]["components"][0]]});
    }
    let id = ChannelId::new(card.channel_id as u64);
    let message = MessageId::new(card.card_message_id as u64);
    let gone = match dispatch_channel_edit(http, id, message, body).await {
        Ok(_) => false,
        Err(e) if done && matches!(super::decision_forums::status(&e), Some(403 | 404)) => true,
        Err(e) => return Err(e.into()),
    };
    cards::displayed(pool, token, card.revision - i64::from(!done), gone).await?;
    Ok(())
}

pub(super) fn recover(shared: &Arc<SharedData>, registry: &Arc<HealthRegistry>) {
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tick.tick().await;
            let (Some(s), Some(r)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            let (Some(pool), Some(ctx)) = (&s.pg_pool, bot_http::context(&s.http)) else {
                break;
            };
            if !s.restart.reconcile_done.load(Ordering::Acquire) {
                continue;
            }
            let rows = sqlx::query_as::<_, (String, i64)>(
                "SELECT card_token,COALESCE(parent_channel_id,channel_id)
                FROM discord_chat_cards WHERE provider=$1 AND expires_at>now()
                AND displayed_revision<revision",
            )
            .bind(s.provider.as_str())
            .fetch_all(pool)
            .await;
            let Ok(rows) = rows else {
                tracing::warn!("card recovery query failed");
                continue;
            };
            for (token, parent) in rows {
                let id = ChannelId::new(parent as u64);
                if channel_has_agent_binding(id, None)
                    && r.shared_for_provider_on_channel(&s.provider, id)
                        .await
                        .is_some_and(|bot| Arc::ptr_eq(&s, &bot))
                    && let Err(error) = resume(pool, &ctx.http, &token).await
                {
                    tracing::warn!(%error,"card recovery deferred");
                }
            }
        }
    });
}

fn bound(data: &Data, id: u64, agent: &str) -> bool {
    binding(id.into()).is_some_and(|(a, p)| a == agent && p == data.provider)
}

struct Form {
    data: Value,
    close: bool,
    numbers: Vec<String>,
    selections: serde_json::Map<String, Value>,
}

fn form(card: &Active<'_>, id: &str) -> Result<Option<Form>, Error> {
    let mut rendered = card.surface.card(card.token, card.revision, Phase::Live)?;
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
    if i.user.bot
        || !matches!(i.data.kind, Kind::Button)
        || !data
            .shared
            .settings
            .read()
            .await
            .allows_human_input(i.user.id.get())
    {
        return Ok(None);
    }
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let t = Trigger::from(i);
    let Some(card) = load(pool, &t, "a2m", data.provider.as_str(), |id, a| {
        bound(data, id, a)
    })
    .await?
    else {
        return Ok(None);
    };
    Ok(form(&card, t.id)?.map(|form| json!({"type":9,"data":form.data})))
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
    let user = m.user.id.get();
    if m.user.bot || !data.shared.settings.read().await.allows_human_input(user) {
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
        user: &m.user,
    };
    let Some(card) = load(pool, &t, "a2m", provider, |id, a| bound(data, id, a)).await? else {
        return Ok(false);
    };
    let Some(form) = form(&card, t.id)? else {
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
    let fields = form.data["components"].as_array().ok_or("invalid form")?;
    if fields.len() != values.len() {
        return Ok(false);
    }
    for row in fields {
        let field = &row["components"][0];
        let id = field["custom_id"].as_str().ok_or("missing field")?;
        let Some(value) = values.get_mut(id) else {
            return Ok(false);
        };
        if field["required"] == true && value == "" {
            return Ok(false);
        }
        if form.numbers.iter().any(|n| n == id) {
            let raw = value.as_str().unwrap_or_default().trim();
            *value = if raw.is_empty() && field["required"] != true {
                Value::Null
            } else if let Some(number) = modal_number(raw) {
                number
            } else {
                return Ok(false);
            };
        }
    }
    values.extend(form.selections);
    let Some(token) = commit(
        pool,
        t,
        provider,
        card,
        ("a2ui-modal", None),
        (Some(Value::Object(values)), form.close),
    )
    .await?
    else {
        return Ok(false);
    };
    resume(pool, http, token).await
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
        Ok(true) => "입력을 기록했습니다.",
        Ok(false) => "현재 이 입력을 받을 수 없습니다.",
        Err(error) => {
            tracing::warn!(%error,"card form unconfirmed");
            "전달 여부를 확인할 수 없습니다."
        }
    };
    m.edit_response(ctx, text_reply::edit().content(answer))
        .await?;
    Ok(())
}

async fn select(http: &Http, i: &ComponentInteraction, data: &Data) -> Result<bool, Error> {
    let user = i.user.id.get();
    let s = data.shared.settings.read().await;
    if i.user.bot || !s.allows_human_input(user) {
        return Ok(false);
    }
    drop(s);
    let pool = data.shared.pg_pool.as_ref().ok_or("postgres unavailable")?;
    let enabled = |id, agent: &str| bound(data, id, agent);
    let token = if let Some(raw) = i.data.custom_id.strip_prefix("a2c:resend:") {
        let t = Trigger::from(i);
        let Some(id) = raw.parse::<u64>().ok().filter(|id| *id != 0) else {
            return Ok(false);
        };
        let Some(input) = super::http::resend_input(http, t.channel.get(), id)
            .await
            .filter(|m| m.author.id == t.user.id)
        else {
            return Ok(false);
        };
        let card = super::http::channel_message_value(http, t.channel, t.message).await?;
        let Some(body) = super::http::card_text(&card["components"]) else {
            return Ok(false);
        };
        if !crate::domain::outbound::alert_origin::retry_notice(body)
            || card["author"]["id"] != i.application_id.to_string()
            || card["message_reference"]["message_id"] != raw
            || card["components"][0]["components"][1]["components"][0]["custom_id"] != t.id
        {
            return Ok(false);
        }
        accept_with_input(
            pool,
            i,
            data.provider.as_str(),
            enabled,
            Some((body.to_owned(), input.content)),
        )
        .await?
    } else {
        accept(pool, i, data.provider.as_str(), enabled).await?
    };
    let Some(token) = token else {
        return Ok(false);
    };
    resume(pool, http, &token).await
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
            _ => json!({"type":4,"data":{"flags":64,"content":"현재 이 양식을 열 수 없습니다."}}),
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
        Ok(true) => "선택을 기록했습니다.",
        Ok(false) if i.data.custom_id.starts_with("a2c:resend:") => {
            "원문을 확인할 수 없어요. 새 글로 보내 주세요."
        }
        Ok(false) => "현재 이 선택을 받을 수 없습니다.",
        Err(error) => {
            tracing::warn!(%error,"card action unconfirmed");
            "전달 여부를 확인할 수 없습니다."
        }
    };
    i.edit_response(ctx, text_reply::edit().content(answer))
        .await?;
    Ok(true)
}
