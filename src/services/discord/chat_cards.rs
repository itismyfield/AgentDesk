use adk_discord::services::discord::a2ui::{Control, RenderedSurface, Surface, SurfaceError};
use axum::http::StatusCode as Code;
use poise::serenity_prelude::{
    ActionRowComponent, ChannelId, ComponentInteraction, ComponentInteractionDataKind as Kind,
    Context, Http, MessageId, ModalInteraction, User,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{Arc, atomic::Ordering};

use super::{
    Data, Error, SharedData,
    http::{dispatch_channel_card, dispatch_channel_edit},
    session_runtime,
    shared_state::health_ports::RuntimeHealth,
    text_reply,
};
use crate::services::{
    channel_roles::config_projection::{
        binding_provider, channel_a2ui_enabled, find_channel_binding,
    },
    provider::ProviderKind,
    session_forwarding::encode_path_segment,
};

#[cfg(test)]
mod tests;

fn binding(id: ChannelId) -> Option<(String, ProviderKind)> {
    if !channel_a2ui_enabled(id, None) {
        return None;
    }
    let cfg = crate::config::runtime_config_optional()?;
    let (agent, key, ch) = find_channel_binding(&cfg, id, None)?;
    Some((agent.id.clone(), binding_provider(agent, key, ch)?))
}

async fn logical(registry: &impl RuntimeHealth, id: ChannelId) -> Option<ChannelId> {
    if let Some(parent) = session_runtime::known_thread_parent(id) {
        return Some(parent.into());
    }
    if find_channel_binding(&crate::config::runtime_config_optional()?, id, None).is_some() {
        return Some(id);
    }
    for (_, shared) in registry.unbound_runtime_snapshot().await.entries {
        if let Some(http) = shared.serenity_http_or_token_fallback()
            && let Ok(Some(parent)) = session_runtime::checked_thread_parent(&http, id).await
        {
            return Some(parent);
        }
    }
    None
}

#[derive(Debug)]
pub(crate) enum PostError {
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
    let route = discord::http::Route::ChannelMessages { channel_id: id }.path();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Code::BAD_GATEWAY)?
        .post(route.replacen("https://discord.com", base, 1))
        .header(reqwest::header::AUTHORIZATION, http.token())
        .header(reqwest::header::USER_AGENT, discord::USER_AGENT)
        .multipart(form.text("payload_json", body.to_string()))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| Code::BAD_GATEWAY)?
        .json()
        .await
        .map_err(|_| Code::BAD_GATEWAY)
}

pub(crate) async fn post(
    registry: &impl RuntimeHealth,
    pool: &PgPool,
    id: ChannelId,
    card: &Value,
) -> Result<Value, PostError> {
    let parent = logical(registry, id).await.ok_or(Code::FORBIDDEN)?;
    let (agent, provider) = binding(parent).ok_or(Code::FORBIDDEN)?;
    let http = registry
        .shared_for_provider_on_channel(&provider, parent)
        .await
        .and_then(|s| s.serenity_http_or_token_fallback())
        .ok_or(Code::SERVICE_UNAVAILABLE)?;
    let target = (agent.as_str(), provider.as_str());
    publish(pool, &http, (id, parent), target, card).await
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
    let rendered = surface.card(&token, 0, false);
    let fallback = rendered.is_err();
    match rendered {
        Ok(rendered) => {
            let message = if rendered.charts.is_empty() {
                send(json!(rendered.message)).await?
            } else {
                post_charts(http, id, &rendered).await?
            };
            if !rendered.controls.is_empty() {
                let insert = sqlx::query("INSERT INTO discord_chat_cards
                    (card_token,channel_id,parent_channel_id,agent_id,provider,card_message_id,snapshot,expires_at)
                    VALUES($1,$2,$3,$4,$5,$6,$7,now()+interval '24 hours')")
                    .bind(&token).bind(id.get() as i64).bind((parent!=id).then_some(parent.get() as i64))
                    .bind(agent).bind(provider).bind(message.id.get() as i64).bind(surface.snapshot());
                if insert.execute(pool).await.is_err() {
                    if let Ok(closed) = surface.card(&token, 0, true) {
                        let _ = dispatch_channel_edit(http, id, message.id, closed.message).await;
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
            channel: i.channel_id,
            message: i.message.id,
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

async fn accept<'a>(
    pool: &PgPool,
    i: &'a ComponentInteraction,
    provider: &str,
    enabled: impl FnOnce(u64, &str) -> bool,
) -> Result<Option<&'a str>, Error> {
    let values = match &i.data.kind {
        Kind::Button => None,
        Kind::StringSelect { values } => Some(values.as_slice()),
        _ => return Ok(None),
    };
    let t = Trigger::from(i);
    let Some(mut card) = load(pool, &t, "a2c", provider, enabled).await? else {
        return Ok(None);
    };
    let Ok(action) = card.surface.activate(card.index, values) else {
        return Ok(None);
    };
    commit(pool, t, provider, card, "a2ui", action).await
}

async fn commit<'a>(
    pool: &PgPool,
    t: Trigger<'a>,
    provider: &str,
    card: Active<'a>,
    origin: &str,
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
        json!({
            "origin_id":format!("{origin}:{token}:r{}:{index}",revision+1),
            "text":action.to_string(),"channel_id":channel.to_string(),"provider":provider,
            "author_discord_user_id":user.to_string(),"source":"a2ui_card","oneShot":close
        })
    });
    let won = sqlx::query(
        "UPDATE discord_chat_cards SET revision=revision+1,snapshot=$6,
        pending_origin=$7::jsonb->>'origin_id',pending_user_id=$8,pending_payload=$7,
        delivery_state=CASE WHEN $7 IS NULL THEN 'idle' ELSE 'pending' END
        WHERE card_token=$1 AND channel_id=$2 AND card_message_id=$3 AND provider=$4 AND revision=$5
        AND displayed_revision=revision AND status='active' AND expires_at>clock_timestamp()
        AND delivery_state IN ('idle','confirmed')",
    )
    .bind(token)
    .bind(channel)
    .bind(t.message.get() as i64)
    .bind(provider)
    .bind(revision)
    .bind(surface.snapshot())
    .bind(payload)
    .bind(user)
    .execute(pool)
    .await?;
    Ok((won.rows_affected() == 1).then_some(token))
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
}

async fn resume(pool: &PgPool, http: &Http, token: &str) -> Result<(), Error> {
    let card = sqlx::query_as::<_, Card>("SELECT agent_id,channel_id,card_message_id,revision,snapshot,
        status='closed' AS closed,CASE WHEN delivery_state='pending' THEN pending_payload END AS pending
        FROM discord_chat_cards WHERE card_token=$1 AND delivery_state!='unknown'
        AND displayed_revision<revision AND expires_at>now()")
        .bind(token).fetch_optional(pool).await?;
    let Some(mut card) = card else { return Ok(()) };
    if let Some(body) = &card.pending {
        let agent = encode_path_segment(&card.agent_id);
        let path = format!("/api/agents/{agent}/turn/deliver");
        let result = super::internal_api::post_card_input(&path, body).await?;
        let state = match result["delivery"].as_str().or(result["error"].as_str()) {
            Some("started" | "queued" | "injected") => "confirmed",
            Some("unconfirmed" | "admission_unknown") => "unknown",
            _ => return Err("card delivery pending".into()),
        };
        card.closed = state == "confirmed" && body["oneShot"] == true;
        let updated = sqlx::query(
            "UPDATE discord_chat_cards SET delivery_state=$3,
            status=CASE WHEN $4 THEN 'closed' ELSE 'active' END
            WHERE card_token=$1 AND revision=$2 AND delivery_state='pending'",
        )
        .bind(token)
        .bind(card.revision)
        .bind(state)
        .bind(card.closed)
        .execute(pool)
        .await?;
        if state == "unknown" {
            return Err("card delivery unconfirmed".into());
        }
        if updated.rows_affected() == 0 {
            return Ok(());
        }
    }
    if let Err(error) = project(pool, http, token, card).await {
        tracing::warn!(%error,"card edit deferred");
    }
    Ok(())
}

async fn project(pool: &PgPool, http: &Http, token: &str, card: Card) -> Result<(), Error> {
    let surface = Surface::publication(&card.snapshot)?;
    let body = surface.card(token, card.revision, card.closed)?.message;
    let id = ChannelId::new(card.channel_id as u64);
    let message = MessageId::new(card.card_message_id as u64);
    let sql = match dispatch_channel_edit(http, id, message, body).await {
        Ok(_) => "UPDATE discord_chat_cards SET displayed_revision=$2 WHERE card_token=$1",
        Err(e) if matches!(super::decision_forums::status(&e), Some(403 | 404)) => {
            "UPDATE discord_chat_cards SET status='closed',expires_at=now() WHERE card_token=$1 AND revision=$2"
        }
        Err(e) => return Err(e.into()),
    };
    let update = sqlx::query(sql).bind(token).bind(card.revision);
    update.execute(pool).await?;
    Ok(())
}

pub(super) fn recover(shared: &Arc<SharedData>, registry: &Arc<impl RuntimeHealth>) {
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tick.tick().await;
            let (Some(s), Some(r)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            let (Some(pool), Some(ctx)) = (&s.pg_pool, s.http.cached_serenity_ctx.get()) else {
                break;
            };
            if !s.restart.reconcile_done.load(Ordering::Acquire) {
                continue;
            }
            let rows = sqlx::query_as::<_, (String, i64)>(
                "SELECT card_token,COALESCE(parent_channel_id,channel_id)
                FROM discord_chat_cards WHERE provider=$1 AND expires_at>now()
                AND delivery_state!='unknown' AND displayed_revision<revision",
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
                if channel_a2ui_enabled(id, None)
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

fn form(card: &Active<'_>, id: &str) -> Result<Option<(Value, bool, Vec<String>)>, Error> {
    let mut rendered = card.surface.card(card.token, card.revision, false)?;
    let Some(Control::Modal {
        mut data,
        close,
        numbers,
    }) = rendered.controls.remove(id)
    else {
        return Ok(None);
    };
    data["custom_id"] = json!(id);
    Ok(Some((data, close, numbers)))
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
    Ok(form(&card, t.id)?.map(|(data, _, _)| json!({"type":9,"data":data})))
}

fn modal_field(row: &Value) -> Option<&Value> {
    match row["type"].as_u64()? {
        1 => match row["components"].as_array()?.as_slice() {
            [field] => Some(field),
            _ => None,
        },
        18 => row.get("component"),
        _ => None,
    }
}

fn modal_number(value: &str) -> Option<Value> {
    use std::sync::LazyLock;
    static NUMBER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\A-?(?:(?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)(?:\.[0-9]+)?|\.[0-9]+)\z")
            .expect("valid decimal format")
    });
    let value = value.trim();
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

fn modal_values(schema: &Value, numbers: &[String], components: &Value) -> Option<Value> {
    let fields = schema["components"].as_array()?;
    let rows = components.as_array()?;
    if fields.len() != rows.len() || !(1..=5).contains(&rows.len()) {
        return None;
    }
    let mut values = serde_json::Map::new();
    for row in rows {
        let input = modal_field(row)?;
        let id = input["custom_id"].as_str()?;
        let field = fields
            .iter()
            .filter_map(modal_field)
            .find(|field| field["custom_id"] == id)?;
        let required = field["required"].as_bool().unwrap_or(true);
        let value = match input["type"].as_u64()? {
            4 if field["type"] == 4 => {
                let value = if input["value"].is_null() {
                    ""
                } else {
                    input["value"].as_str()?
                };
                if value.encode_utf16().count() > 4000 || required && value.is_empty() {
                    return None;
                }
                if numbers.iter().any(|n| n == id) {
                    if value.trim().is_empty() && !required {
                        Value::Null
                    } else {
                        modal_number(value)?
                    }
                } else {
                    json!(value)
                }
            }
            3 if field["type"] == 3 => match input["values"].as_array()?.as_slice() {
                [] if !required => Value::Null,
                [value]
                    if value.is_string()
                        && field["options"]
                            .as_array()?
                            .iter()
                            .any(|option| option["value"] == *value) =>
                {
                    value.clone()
                }
                _ => return None,
            },
            _ => return None,
        };
        if values.insert(id.to_owned(), value).is_some() {
            return None;
        }
    }
    Some(Value::Object(values))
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
        channel: m.channel_id,
        message: message.id,
        user: &m.user,
    };
    let Some(card) = load(pool, &t, "a2m", provider, |id, a| bound(data, id, a)).await? else {
        return Ok(false);
    };
    let Some((schema, close, numbers)) = form(&card, t.id)? else {
        return Ok(false);
    };
    if m.data.components.len() > 5 {
        return Ok(false);
    }
    let components = Value::Array(
        m.data
            .components
            .iter()
            .map(|row| match u8::from(row.kind) {
                18 if row.components.is_empty() => json!({"type":18,"component":row.component}),
                1 if row.component.is_none() => match row.components.as_slice() {
                    [ActionRowComponent::InputText(input)] => json!({"type":1,"components":[
                        {"type":4,"custom_id":input.custom_id,"value":input.value}
                    ]}),
                    _ => Value::Null,
                },
                _ => Value::Null,
            })
            .collect(),
    );
    let Some(values) = modal_values(&schema, &numbers, &components) else {
        return Ok(false);
    };
    let Some(token) = commit(pool, t, provider, card, "a2ui-modal", (Some(values), close)).await?
    else {
        return Ok(false);
    };
    resume(pool, http, token).await?;
    Ok(true)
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
    let Some(token) = accept(pool, i, data.provider.as_str(), enabled).await? else {
        return Ok(false);
    };
    resume(pool, http, token).await?;
    Ok(true)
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
