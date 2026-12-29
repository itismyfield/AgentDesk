use super::ids::{channel_id, sdk_channel, sdk_message, sdk_user};
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
use crate::services::chat::outbound::raw_output::certainly_unsent;
use crate::services::chat::outbound::rest::{discord_json, discord_request};
use adk_runtime::services::channel_roles::config_projection::channel_link_previews_enabled;
use adk_runtime::services::discord_http::rest_admission::admitted;
use futures::future::BoxFuture;
use poise::serenity_prelude as serenity;
use serenity::http::{LightMethod, Request, Route};
use serenity::{CreateActionRow, CreateMessage, EditMessage, Message, MessageFlags};

const IDLE_RECAP_CLEAR_BUTTON_PREFIX: &str = "idle_recap:clear:";

fn message_is_idle_recap_card(message: &serenity::Message) -> bool {
    let text = message.content.trim_start();
    let mut components = message.components.iter().flat_map(|row| &row.components);
    (text == "📦" || text.starts_with("📦 "))
        && components.any(|component| {
            matches!(
                component,
                serenity::ActionRowComponent::Button(serenity::Button {
                    data: serenity::ButtonKind::NonLink { custom_id, .. }, ..
                }) if custom_id.starts_with(IDLE_RECAP_CLEAR_BUTTON_PREFIX)
            )
        })
}

pub async fn delete_captured_idle_recap_card(
    http: &serenity::Http,
    channel_id: u64,
    message_id: u64,
) {
    let channel = ChannelId::new(channel_id);
    let message = MessageId::new(message_id);
    match adk_runtime::services::discord_http::admitted(
        http.get_message(sdk_channel(channel), sdk_message(message)),
    )
    .await
    {
        Ok(current) if message_is_idle_recap_card(&current) => {
            let result = delete_channel_message(http, channel, message).await;
            crate::services::observability::emit_relay_delete_result(
                "",
                channel_id,
                message_id,
                "idle_recap_previous_card",
                "delete_nonterminal",
                &result,
            );
        }
        Ok(current) => {
            tracing::warn!(
                channel_id = channel_id,
                message_id = message_id,
                author_id = current.author.id.get(),
                "idle_recap: preserving recorded message because it is not an idle recap card"
            );
        }
        Err(error) => {
            tracing::debug!(
                channel_id = channel_id,
                message_id = message_id,
                error = %error,
                "idle_recap: previous card probe failed; skipping destructive delete"
            );
        }
    }
}

pub const NO_LINK_PREVIEWS: MessageFlags = MessageFlags::SUPPRESS_EMBEDS;

pub fn relay_allowed_mentions() -> serenity::CreateAllowedMentions {
    serenity::CreateAllowedMentions::new()
        .all_users(true)
        .everyone(false)
        .all_roles(false)
}

pub fn relay_message_payload(content: &str, flags: MessageFlags) -> serde_json::Value {
    serde_json::json!({
        "content": content,
        "flags": flags.bits(),
        "allowed_mentions": relay_allowed_mentions(),
    })
}

pub fn link_preview_flags(agent_channel: Option<ChannelId>) -> MessageFlags {
    if agent_channel.is_some_and(channel_link_previews_enabled) {
        MessageFlags::empty()
    } else {
        NO_LINK_PREVIEWS
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct ArchivedPublicPage {
    pub threads: Vec<serenity::GuildChannel>,
    pub has_more: bool,
}

pub fn text_message(agent_channel: Option<ChannelId>) -> CreateMessage {
    CreateMessage::new().flags(link_preview_flags(agent_channel))
}

const DISCORD_EMPTY_MESSAGE_SENTINEL: &str = "\u{200b}";
const DISCORD_CONTENT_HARD_CAP_UNITS: usize = crate::domain::message_split::DISCORD_MSG_LIMIT;
const DISCORD_CONTENT_LIMIT_ERROR: &str =
    "Invalid Form Body (content: BASE_TYPE_MAX_LENGTH Must be 2000 or fewer in length)";

pub fn classify_discord_post_error(error: serenity::Error) -> DispatchMessagePostError {
    let detail = crate::utils::redact::redact_known_secrets(&error.to_string());
    let lowered = detail.to_ascii_lowercase();
    let kind = if detail.contains("BASE_TYPE_MAX_LENGTH")
        || lowered.contains("2000 or fewer in length")
        || lowered.contains("length")
    {
        DispatchMessagePostErrorKind::MessageTooLong
    } else {
        DispatchMessagePostErrorKind::Other
    };
    if let serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) = &error
        && let Ok(status) = reqwest::StatusCode::from_u16(response.status_code.as_u16())
    {
        return DispatchMessagePostError::http(
            kind,
            status,
            i64::try_from(response.error.code).ok(),
            detail,
        );
    }
    DispatchMessagePostError::new(kind, detail).with_unsent(certainly_unsent(&error))
}

pub fn is_unknown_message(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
        if response.status_code.as_u16() == 404 && response.error.code == 10008)
}

pub fn is_missing_message_or_channel(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
        if response.status_code.as_u16() == 404 && matches!(response.error.code, 10003 | 10008))
}

pub(in crate::services::chat) fn discord_content_or_zwsp(
    content: &str,
) -> Result<&str, &'static str> {
    let content = if content.is_empty() {
        DISCORD_EMPTY_MESSAGE_SENTINEL
    } else {
        content
    };
    let content_units = super::formatting::discord_message_units(content);
    if content_units > DISCORD_CONTENT_HARD_CAP_UNITS {
        tracing::error!(
            content_units,
            hard_cap_units = DISCORD_CONTENT_HARD_CAP_UNITS,
            "Discord outbound content rejected before dispatch: internal length cap exceeded"
        );
        return Err(DISCORD_CONTENT_LIMIT_ERROR);
    }
    Ok(content)
}

pub(super) fn outbound_text(
    content: &str,
    flags: MessageFlags,
    reference: Option<(ChannelId, MessageId)>,
    required: bool,
    nonce: Option<&str>,
) -> CreateMessage {
    let mut message = CreateMessage::new()
        .flags(flags)
        .content(content)
        .allowed_mentions(relay_allowed_mentions());
    if let Some((channel, id)) = reference {
        message = message.reference_message(
            serenity::MessageReference::from((sdk_channel(channel), sdk_message(id)))
                .fail_if_not_exists(required),
        );
    }
    if let Some(nonce) = nonce {
        message = message
            .nonce(serenity::Nonce::String(nonce.into()))
            .enforce_nonce(true);
    }
    message
}

use serde_json::{Value, json};
#[derive(Debug, serde::Serialize)]
pub struct DiscordMessage {
    flags: u64,
    allowed_mentions: Value,
    pub(super) components: [Value; 1],
}

impl DiscordMessage {
    pub fn container(components: Vec<Value>, allowed_mentions: Value) -> Self {
        Self {
            flags: (1 << 15) | NO_LINK_PREVIEWS.bits(),
            allowed_mentions,
            components: [json!({"type": 17, "components": components})],
        }
    }

    pub fn accent(mut self, color: u32) -> Self {
        self.components[0]["accent_color"] = json!(color);
        self
    }
}

pub fn subagent_message(text: &str, status: &str, button: Option<Value>) -> DiscordMessage {
    let color = match status {
        "진행 중" => 0x3498DB,
        "완료" => 0x2ECC71,
        "실패" => 0xE74C3C,
        _ => 0x95A5A6,
    };
    let text = json!({"type": 10, "content": text});
    let parts = std::iter::once(text).chain(button).collect();
    DiscordMessage::container(parts, json!({"parse": []})).accent(color)
}

pub(super) fn message_payload(
    message: impl serde::Serialize,
    status: Option<&str>,
    edit: bool,
) -> serde_json::Value {
    let mut payload = json!(message);
    let Some(text) = payload["content"].as_str() else {
        return payload;
    };
    if status.is_none() && crate::domain::outbound::alert_origin::notice_body(text).is_none() {
        return payload;
    }
    let mut card = json!(subagent_message(
        text,
        status.unwrap_or_default(),
        payload["components"][0].as_object().map(|row| json!(row))
    ));
    for key in ["nonce", "enforce_nonce", "message_reference"] {
        if let Some(value) = payload.get_mut(key) {
            card[key] = value.take();
        }
    }
    if edit {
        card["content"] = json!(null);
        card["poll"] = json!(null);
        card["embeds"] = json!([]);
        card["sticker_ids"] = json!([]);
    }
    card
}

fn channel_message_builder(
    agent_channel: Option<ChannelId>,
    content: &str,
    reference: Option<(ChannelId, MessageId)>,
    nonce: Option<&str>,
) -> Result<CreateMessage, &'static str> {
    Ok(outbound_text(
        discord_content_or_zwsp(content)?,
        link_preview_flags(agent_channel),
        reference,
        true,
        nonce,
    ))
}

pub(super) async fn send_notice(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: &str,
) -> serenity::Result<Message> {
    let message =
        channel_message_builder(None, content, None, None).map_err(serenity::Error::Other)?;
    post_message(http, channel_id, message_payload(message, None, false)).await
}

pub async fn send_channel_message(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: &str,
) -> serenity::Result<Message> {
    let message =
        channel_message_builder(None, content, None, None).map_err(serenity::Error::Other)?;
    dispatch_channel_message(http, channel_id, message).await
}

pub async fn send_channel_message_reply(
    http: &serenity::Http,
    original: &Message,
    content: impl Into<String>,
) -> serenity::Result<Message> {
    let reply = text_message(None)
        .content(content)
        .reference_message(original)
        .allowed_mentions(relay_allowed_mentions().replied_user(false));
    post_message(
        http,
        channel_id(original.channel_id),
        message_payload(reply, None, false),
    )
    .await
}

pub async fn send_channel_message_pinging_only(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: &str,
    reply_to: Option<MessageId>,
    pinged: Option<crate::domain::ids::UserId>,
) -> serenity::Result<Message> {
    let reference = reply_to.map(|id| (channel_id, id));
    let message = channel_message_builder(Some(channel_id), content, reference, None)
        .map_err(serenity::Error::Other)?
        .allowed_mentions(serenity::CreateAllowedMentions::new().users(pinged.map(sdk_user)));
    post_message(http, channel_id, message).await
}

pub async fn dispatch_channel_message(
    http: &serenity::Http,
    channel_id: ChannelId,
    message: CreateMessage,
) -> serenity::Result<Message> {
    dispatch_channel_message_with_policy(http, channel_id, message, false, None).await
}

pub async fn dispatch_untrusted_channel_text(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: String,
) -> serenity::Result<Message> {
    let message = CreateMessage::new().content(content);
    dispatch_channel_message_with_policy(http, channel_id, message, true, Some(channel_id)).await
}

pub async fn dispatch_channel_message_with_policy(
    http: &serenity::Http,
    channel_id: ChannelId,
    message: CreateMessage,
    untrusted_text: bool,
    agent_channel: Option<ChannelId>,
) -> serenity::Result<Message> {
    let message = if untrusted_text {
        message.allowed_mentions(serenity::CreateAllowedMentions::new().replied_user(false))
    } else {
        message.allowed_mentions(relay_allowed_mentions())
    };
    let mut payload = serde_json::to_value(&message)?;
    let flags = text_flags(&payload, agent_channel);
    if let Some(flags) = flags
        && payload["attachments"].as_array().is_some_and(Vec::is_empty)
    {
        payload["flags"] = flags.bits().into();
        return post_message(http, channel_id, payload).await;
    }
    let message = match flags {
        Some(flags) => message.flags(flags),
        None => message,
    };
    admitted("post", sdk_channel(channel_id).send_message(http, message)).await
}

pub(in crate::services::chat) async fn send_notice_with_reference(
    http: &serenity::Http,
    channel: ChannelId,
    content: &str,
    reference_channel: ChannelId,
    message: MessageId,
) -> serenity::Result<Message> {
    let notice = channel_message_builder(None, content, Some((reference_channel, message)), None)
        .map_err(serenity::Error::Other)?;
    post_message(http, channel, message_payload(notice, None, false)).await
}

pub async fn send_channel_message_with_components(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: &str,
    components: Vec<CreateActionRow>,
) -> serenity::Result<Message> {
    send_components_with_nonce(http, channel_id, content, components, None).await
}

pub async fn send_components_with_nonce(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: &str,
    components: Vec<CreateActionRow>,
    nonce: Option<&str>,
) -> serenity::Result<Message> {
    let message = channel_message_builder(None, content, None, nonce)
        .map_err(serenity::Error::Other)?
        .components(components);
    dispatch_channel_message(http, channel_id, message).await
}

fn channel_edit_builder(
    content: Option<&str>,
    components: Option<Vec<CreateActionRow>>,
) -> Result<EditMessage, &'static str> {
    let mut edit = EditMessage::new().allowed_mentions(relay_allowed_mentions());
    if let Some(content) = content {
        edit = edit.content(discord_content_or_zwsp(content)?);
    }
    if let Some(components) = components {
        edit = edit.components(components);
    }
    Ok(edit)
}

pub async fn edit_channel_message_with_components<'a>(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    content: impl Into<Option<&'a str>>,
    components: Vec<CreateActionRow>,
) -> serenity::Result<Message> {
    let edit =
        channel_edit_builder(content.into(), Some(components)).map_err(serenity::Error::Other)?;
    dispatch_channel_edit(http, channel_id, message_id, edit).await
}

pub async fn edit_channel_message(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    content: &str,
) -> serenity::Result<Message> {
    let edit = channel_edit_builder(Some(content), None).map_err(serenity::Error::Other)?;
    dispatch_channel_edit(http, channel_id, message_id, edit).await
}

pub(super) async fn resend_input(http: &serenity::Http, channel: u64, id: u64) -> Option<Message> {
    let message: Message = serde_json::from_value(
        channel_message_value(http, ChannelId::new(channel), MessageId::new(id))
            .await
            .ok()?,
    )
    .ok()?;
    (message.channel_id.get() == channel
        && message.id.get() == id
        && !message.author.bot
        && message.webhook_id.is_none()
        && !message.content.trim().is_empty()
        && message.attachments.is_empty())
    .then_some(message)
}

pub(super) fn notice_title(raw: &serde_json::Value) -> Option<&str> {
    crate::domain::outbound::alert_origin::notice_body(card_text(&raw["components"])?)
        .and_then(|body| body.lines().next())
        .filter(|title| !title.is_empty())
}

pub(super) fn card_text(components: &serde_json::Value) -> Option<&str> {
    let first = &components[0];
    let text = &first["components"][0];
    (first["type"] == 17 && text["type"] == 10)
        .then(|| text["content"].as_str())
        .flatten()
}

pub(super) fn observed_message(mut raw: serde_json::Value) -> serenity::Result<Message> {
    if raw["content"] == ""
        && let Some(text) = card_text(&raw["components"])
    {
        raw["content"] = text.into();
    }
    Ok(serde_json::from_value(raw)?)
}

pub(super) async fn observed(
    http: &serenity::Http,
    channel: u64,
    id: std::num::NonZeroU64,
) -> serenity::Result<Message> {
    observed_message(
        channel_message_value(http, ChannelId::new(channel), MessageId::new(id.get())).await?,
    )
}

pub(super) async fn raw_history(
    http: &serenity::Http,
    channel: u64,
    cursor: Option<(&'static str, u64)>,
    limit: usize,
) -> serenity::Result<Vec<serde_json::Value>> {
    let mut params = vec![("limit", limit.min(100).to_string())];
    params.extend(cursor.map(|(key, id)| (key, id.to_string())));
    let route = Route::ChannelMessages {
        channel_id: serenity::ChannelId::new(channel),
    };
    discord_json(
        http,
        Request::new(route, LightMethod::Get).params(Some(params)),
        "history",
    )
    .await
}

pub(super) async fn history(
    http: &serenity::Http,
    channel: u64,
    cursor: Option<(&'static str, u64)>,
    limit: usize,
) -> serenity::Result<Vec<Message>> {
    raw_history(http, channel, cursor, limit)
        .await?
        .into_iter()
        .map(observed_message)
        .collect()
}

pub async fn channel_message_value(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
) -> serenity::Result<serde_json::Value> {
    let route = Route::ChannelMessage {
        channel_id: sdk_channel(channel_id),
        message_id: sdk_message(message_id),
    };
    discord_json(http, Request::new(route, LightMethod::Get), "read").await
}

pub(super) enum Handoff {
    Ordinary,
    Received(Box<Message>),
    Duplicate,
}

pub(super) async fn handoff_input(
    pool: &sqlx::PgPool,
    scope: &str,
    input: Option<&str>,
    message: Option<u64>,
) -> anyhow::Result<(String, Option<u64>)> {
    use crate::db::postgres::shared_config::{Setting, insert_discord_handoff};
    let entry = Setting("discord_handoff", scope);
    if let Some(input) = input {
        let pending = serde_json::to_string(&(input, None::<u64>))?;
        if insert_discord_handoff(pool, scope, &pending).await? {
            return Ok((input.to_owned(), None));
        }
    }
    let raw = entry.read(pool).await?.ok_or(sqlx::Error::RowNotFound)?;
    let (text, posted): (String, Option<u64>) = serde_json::from_str(&raw)?;
    if let Some(id) = message
        && posted.is_none()
    {
        let confirmed = serde_json::to_string(&(&text, id))?;
        if entry.exchange(pool, &raw, &confirmed).await? {
            return Ok((text, Some(id)));
        }
        let current = entry.read(pool).await?.ok_or(sqlx::Error::RowNotFound)?;
        return Ok(serde_json::from_str(&current)?);
    }
    Ok((text, posted))
}

pub(super) const HANDOFF_TAG: &str = "agentdesk:handoff:";

pub(super) fn handoff_token(message: &Message) -> Option<&str> {
    if !message.author.bot || message.webhook_id.is_some() || message.interaction_metadata.is_some()
    {
        return None;
    }
    let serenity::ActionRowComponent::Button(serenity::Button {
        data: serenity::ButtonKind::NonLink { custom_id, .. },
        disabled: true,
        ..
    }) = message.components.last()?.components.first()?
    else {
        return None;
    };
    custom_id.strip_prefix(HANDOFF_TAG)
}

pub(super) async fn original_handoff(
    pool: Option<&sqlx::PgPool>,
    message: &Message,
    command: Option<u64>,
) -> serenity::Result<Handoff> {
    let Some(token) = handoff_token(message) else {
        return Ok(Handoff::Ordinary);
    };
    if command != Some(message.author.id.get()) {
        return Ok(Handoff::Ordinary);
    }
    let unavailable = || serenity::Error::Other("요청 본문을 읽지 못했어요.");
    let scope = format!("{}:{token}", message.channel_id);
    let id = message.id.get();
    use crate::db::postgres::shared_config::HANDOFF_DAYS;
    let input = handoff_input(pool.ok_or_else(unavailable)?, &scope, None, Some(id)).await;
    if let Err(e) = &input
        && matches!(
            e.downcast_ref::<sqlx::Error>(),
            Some(sqlx::Error::RowNotFound)
        )
        && chrono::Utc::now() - *message.id.created_at()
            > chrono::Duration::days(HANDOFF_DAYS.into())
    {
        return Ok(Handoff::Duplicate);
    }
    let (text, posted) = input.map_err(|_| unavailable())?;
    if posted != Some(id) {
        return Ok(Handoff::Duplicate);
    }
    let mut restored = Box::new(message.clone());
    restored.content = text;
    restored.attachments.clear();
    Ok(Handoff::Received(restored))
}

pub async fn dispatch_channel_card(
    http: &serenity::Http,
    channel_id: ChannelId,
    card: &impl serde::Serialize,
) -> serenity::Result<Message> {
    post_message(http, channel_id, without_link_previews(card)?).await
}

pub(super) fn post_request(channel_id: ChannelId) -> Request<'static> {
    Request::new(
        Route::ChannelMessages {
            channel_id: sdk_channel(channel_id),
        },
        LightMethod::Post,
    )
}

pub(super) fn post_message<'a>(
    http: &'a serenity::Http,
    channel_id: ChannelId,
    message: impl serde::Serialize,
) -> BoxFuture<'a, serenity::Result<Message>> {
    let payload = serde_json::to_value(message);
    Box::pin(async move { write_message(http, post_request(channel_id), payload?).await })
}

fn text_flags(
    payload: &serde_json::Value,
    agent_channel: Option<ChannelId>,
) -> Option<serenity::MessageFlags> {
    let embeds = payload["embeds"].as_array();
    embeds.is_none_or(|items| items.is_empty()).then(|| {
        serenity::MessageFlags::from_bits_retain(payload["flags"].as_u64().unwrap_or(0))
            | link_preview_flags(agent_channel)
    })
}

fn without_link_previews(message: impl serde::Serialize) -> serde_json::Result<serde_json::Value> {
    let mut payload = serde_json::to_value(message)?;
    if (payload["content"].is_string() || payload["flags"].is_number())
        && let Some(flags) = text_flags(&payload, None)
    {
        payload["flags"] = flags.bits().into();
    }
    Ok(payload)
}

pub async fn dispatch_channel_edit(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
    edit: impl serde::Serialize,
) -> serenity::Result<Message> {
    let route = Route::ChannelMessage {
        channel_id: sdk_channel(channel_id),
        message_id: sdk_message(message_id),
    };
    let request = Request::new(route, LightMethod::Patch);
    Box::pin(write_message(http, request, without_link_previews(edit)?)).await
}

async fn write_message(
    http: &serenity::Http,
    request: Request<'_>,
    payload: serde_json::Value,
) -> serenity::Result<Message> {
    if let Some(content) = payload["content"].as_str() {
        let len = content.chars().count();
        if len > DISCORD_CONTENT_HARD_CAP_UNITS {
            return Err(
                serenity::ModelError::MessageTooLong(len - DISCORD_CONTENT_HARD_CAP_UNITS).into(),
            );
        }
    }
    let send = |payload: &serde_json::Value| {
        discord_json(
            http,
            request
                .clone()
                .body(Some(serde_json::to_vec(payload).expect("JSON value"))),
            "post",
        )
    };
    let raw = match send(&payload).await {
        Err(serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(ref e)))
            if e.status_code.as_u16() == 400
                && e.error.code == 50035
                && request.method_ref() == &LightMethod::Post
                && payload["components"][1].is_null()
                && payload["components"][0]["components"][1].is_null()
                && let Some(text) = card_text(&payload["components"])
                && crate::domain::outbound::alert_origin::notice_body(text).is_some() =>
        {
            let mut plain = payload.clone();
            plain["content"] = text.into();
            plain["flags"] = NO_LINK_PREVIEWS.bits().into();
            plain["components"] = serde_json::json!([]);
            send(&plain).await?
        }
        result => result?,
    };
    observed_message(raw)
}

pub async fn delete_channel_message(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
) -> serenity::Result<()> {
    let route = Route::ChannelMessage {
        channel_id: sdk_channel(channel_id),
        message_id: sdk_message(message_id),
    };
    discord_request(http, Request::new(route, LightMethod::Delete), "delete")
        .await
        .map(drop)
}

#[cfg(test)]
#[path = "http/tests"]
mod tests {
    use super::relay_allowed_mentions;
    use super::{
        DISCORD_CONTENT_LIMIT_ERROR, DISCORD_EMPTY_MESSAGE_SENTINEL, channel_edit_builder,
        edit_channel_message, edit_channel_message_with_components, send_channel_message,
        send_channel_message_with_components, send_notice_with_reference,
    };
    use crate::domain::ids::{ChannelId, MessageId};
    use crate::domain::message_split::DISCORD_MSG_LIMIT;
    use crate::services::chat::formatting::discord_message_units;
    use poise::serenity_prelude::{CreateActionRow, CreateButton, EditMessage, HttpBuilder};

    #[tokio::test]
    async fn discord_send_and_edit_reject_oversized_content_before_network() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback listener");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let http = HttpBuilder::new("test-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        let channel = ChannelId::new(4_055);
        let message = MessageId::new(90_062);
        let content = format!("{}x", "😀".repeat(DISCORD_MSG_LIMIT / 2));
        assert_eq!(discord_message_units(&content), DISCORD_MSG_LIMIT + 1);

        let results = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            [
                ("send", send_channel_message(&http, channel, &content).await),
                (
                    "send with reference",
                    send_notice_with_reference(&http, channel, &content, channel, message).await,
                ),
                (
                    "send with components",
                    send_channel_message_with_components(&http, channel, &content, Vec::new())
                        .await,
                ),
                (
                    "edit with components",
                    edit_channel_message_with_components(
                        &http,
                        channel,
                        message,
                        Some(content.as_str()),
                        Vec::new(),
                    )
                    .await,
                ),
                (
                    "edit",
                    edit_channel_message(&http, channel, message, &content).await,
                ),
            ]
        })
        .await
        .expect("oversized content must be rejected before waiting for HTTP");
        for (operation, result) in results {
            assert!(
                matches!(result, Err(super::serenity::Error::Other(error)) if error == DISCORD_CONTENT_LIMIT_ERROR),
                "{operation} must preserve the exact content-limit error"
            );
        }
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "oversized send/edit content must create no network connections"
        );
    }

    #[tokio::test]
    async fn p2_allowed_mentions_sdk_reply_wire_preserves_reference_and_no_author_ping() {
        let (address, request) = recording_error_server();
        let http = HttpBuilder::new("test-token")
            .proxy(format!("http://{address}"))
            .ratelimiter_disabled(true)
            .default_allowed_mentions(relay_allowed_mentions())
            .build();
        let mut original = super::serenity::Message::default();
        original.id = super::serenity::MessageId::new(90_062);
        original.channel_id = super::serenity::ChannelId::new(4_055);
        original.guild_id = Some(super::serenity::GuildId::new(70_001));
        original.author.id = super::serenity::UserId::new(70_002);
        original.content = "!restart original command".to_owned();
        let content = "<@1234> @everyone @here <@&5678> original reply body";
        let response = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            super::send_channel_message_reply(&http, &original, content),
        )
        .await
        .expect("reply returns from owned HTTP boundary");
        let (line, body) = request.join().expect("reply request recorded");
        assert!(line.starts_with("POST "));
        assert!(line.contains("/channels/4055/messages"));
        let error = response.expect_err("owned fixture deliberately rejects the reply");
        assert!(matches!(
            error,
            super::serenity::Error::Http(super::serenity::http::HttpError::UnsuccessfulRequest(response))
                if response.status_code.as_u16() == 400 && response.error.code == 50035
        ));
        assert_eq!(body["content"], content);
        assert_eq!(
            body["flags"],
            poise::serenity_prelude::MessageFlags::SUPPRESS_EMBEDS.bits()
        );
        assert_eq!(original.content, "!restart original command");
        assert_eq!(body["message_reference"]["message_id"], "90062");
        assert_eq!(body["message_reference"]["channel_id"], "4055");
        assert_eq!(body["message_reference"]["guild_id"], "70001");
        assert!(body["message_reference"]["fail_if_not_exists"].is_null());
        assert_eq!(body["allowed_mentions"]["replied_user"], false);
        assert_eq!(
            body["allowed_mentions"]["parse"],
            serde_json::json!(["users"])
        );
    }

    #[test]
    fn relay_allowed_mentions_suppresses_everyone_and_roles_allows_users() {
        let value = serde_json::to_value(relay_allowed_mentions()).expect("serialize");
        let parse: Vec<String> = value
            .get("parse")
            .and_then(|p| p.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            parse.iter().any(|p| p == "users"),
            "users allowed: {parse:?}"
        );
        assert!(
            !parse.iter().any(|p| p == "everyone"),
            "everyone suppressed: {parse:?}"
        );
        assert!(
            !parse.iter().any(|p| p == "roles"),
            "roles suppressed: {parse:?}"
        );
    }

    fn control_components() -> Vec<CreateActionRow> {
        vec![CreateActionRow::Buttons(vec![
            CreateButton::new("fixture-consent").label("Allow"),
        ])]
    }

    fn assert_request_mentions_are_safe(value: &serde_json::Value) {
        let parse = value["allowed_mentions"]["parse"]
            .as_array()
            .expect("explicit mention policy");
        assert!(parse.iter().any(|value| value == "users"));
        assert!(
            !parse
                .iter()
                .any(|value| value == "everyone" || value == "roles")
        );
    }

    #[test]
    fn component_edits_preserve_absent_body_and_explicit_component_removal() {
        let preserve = serde_json::to_value(
            channel_edit_builder(None, Some(Vec::new())).expect("disable components"),
        )
        .expect("serialize disable request");
        assert!(
            preserve.get("content").is_none(),
            "disabling controls must omit content rather than replace the current body"
        );
        assert_eq!(preserve["components"], serde_json::json!([]));
        assert_request_mentions_are_safe(&preserve);

        for content in ["replacement body", ""] {
            let replacement = serde_json::to_value(
                channel_edit_builder(Some(content), Some(control_components()))
                    .expect("replace controls and body"),
            )
            .expect("serialize replacement request");
            assert_eq!(
                replacement["content"],
                if content.is_empty() {
                    DISCORD_EMPTY_MESSAGE_SENTINEL
                } else {
                    content
                }
            );
            assert_eq!(
                replacement["components"][0]["components"][0]["custom_id"],
                "fixture-consent"
            );
            assert_request_mentions_are_safe(&replacement);
        }
    }

    #[test]
    fn preview_policy_preserves_native_embeds_and_ors_other_message_flags() {
        use serde_json::json;
        assert!(
            super::text_flags(
                &json!({"embeds": [{"title": "설정"}], "content": "모델"}),
                None
            )
            .is_none()
        );
        for bits in [0, 64, 4096, 32768] {
            let input =
                json!({"flags": bits, "embeds": [], "attachments": [{"filename":"이미지.png"}]});
            assert_eq!(super::text_flags(&input, None).unwrap().bits(), bits | 4);
        }
    }

    #[test]
    fn ordinary_edit_keeps_its_body_and_leaves_components_unspecified() {
        let actual = serde_json::to_value(
            channel_edit_builder(Some("ordinary body"), None).expect("ordinary edit"),
        )
        .expect("serialize ordinary edit");
        let expected = serde_json::to_value(
            EditMessage::new()
                .content("ordinary body")
                .allowed_mentions(relay_allowed_mentions()),
        )
        .expect("serialize existing ordinary edit contract");
        assert_eq!(actual, expected);
        assert!(actual.get("components").is_none());
        assert_request_mentions_are_safe(&actual);
    }

    fn recording_error_server() -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<(String, serde_json::Value)>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("owned loopback listener");
        let address = listener.local_addr().expect("owned address");
        listener.set_nonblocking(true).expect("nonblocking accept");
        let task = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "request reaches owned HTTP boundary"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("owned accept failed: {error}"),
                }
            };
            socket
                .set_nonblocking(false)
                .expect("blocking reads on accepted socket");
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .expect("bounded request read");
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            let header_end = loop {
                let count = socket.read(&mut buffer).expect("request bytes");
                assert!(count > 0, "request headers reach the owned boundary");
                request.extend_from_slice(&buffer[..count]);
                if let Some(position) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    break position + 4;
                }
            };
            let headers = String::from_utf8(request[..header_end].to_vec()).expect("HTTP headers");
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then_some(value.trim())
                })
                .expect("JSON request has a content length")
                .parse()
                .expect("content length is numeric");
            while request.len() < header_end + length {
                let count = socket.read(&mut buffer).expect("JSON body bytes");
                assert!(count > 0, "request body is complete");
                request.extend_from_slice(&buffer[..count]);
            }
            let body = serde_json::from_slice(&request[header_end..header_end + length])
                .expect("control request JSON");
            let response = r#"{"code":50035,"message":"fixture rejection","errors":{}}"#;
            write!(socket, "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response)
                .expect("owned error response");
            (
                headers.lines().next().expect("request line").to_owned(),
                body,
            )
        });
        (address, task)
    }

    #[tokio::test]
    async fn component_requests_share_dispatch_and_preserve_http_error_classification() {
        let channel = ChannelId::new(4_055);
        let message = MessageId::new(90_062);
        for operation in ["send", "replace", "disable"] {
            let (address, request) = recording_error_server();
            let http = HttpBuilder::new("test-token")
                .proxy(format!("http://{address}"))
                .ratelimiter_disabled(true)
                .build();
            let response = tokio::time::timeout(std::time::Duration::from_secs(3), async {
                match operation {
                    "send" => {
                        send_channel_message_with_components(
                            &http,
                            channel,
                            "control body",
                            control_components(),
                        )
                        .await
                    }
                    "replace" => {
                        edit_channel_message_with_components(
                            &http,
                            channel,
                            message,
                            Some("replacement body"),
                            control_components(),
                        )
                        .await
                    }
                    _ => {
                        edit_channel_message_with_components(
                            &http,
                            channel,
                            message,
                            None::<&str>,
                            Vec::new(),
                        )
                        .await
                    }
                }
            })
            .await
            .expect("owned HTTP error returns promptly");
            let (line, body) = request.join().expect("owned request recorded");
            assert!(line.starts_with(if operation == "send" {
                "POST "
            } else {
                "PATCH "
            }));
            assert!(line.contains("/channels/4055/messages"));
            if operation != "send" {
                assert!(line.contains("/channels/4055/messages/90062"));
            }
            if operation == "disable" {
                assert!(body.get("flags").is_none());
                assert!(
                    body.get("content").is_none(),
                    "body-preserving PATCH omits content"
                );
                assert_eq!(body["components"], serde_json::json!([]));
            } else {
                assert_eq!(body["flags"], super::NO_LINK_PREVIEWS.bits());
                assert_eq!(
                    body["content"],
                    if operation == "send" {
                        "control body"
                    } else {
                        "replacement body"
                    }
                );
                assert_eq!(
                    body["components"][0]["components"][0]["custom_id"],
                    "fixture-consent"
                );
            }
            assert_request_mentions_are_safe(&body);
            let error = response.expect_err("owned fixture deliberately rejects the request");
            assert!(
                matches!(
                    &error,
                    super::serenity::Error::Http(super::serenity::http::HttpError::UnsuccessfulRequest(response))
                        if response.status_code.as_u16() == 400 && response.error.code == 50035
                ),
                "shared dispatch must preserve the exact HTTP status and Discord error code"
            );
        }
    }

    #[test]
    fn agent_text_follows_live_parent_but_controls_do_not() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        use crate::services::chat::formatting::text_reply;
        use crate::services::chat::test_fixtures::discord_http::MockDiscord;
        use adk_runtime::services::session_host::surface_policy::{
            Relation, force_relation_for_test,
        };
        isolated(|| {
            let fixture = Fixture::new();
            let omitted = "agents:\n  - id: relay\n    name: Relay\n    channels:\n      claude: {id: '42'}\n";
            fixture.install(
                omitted,
                &omitted.replace("    channels:", "    link_previews: true\n    channels:"),
            );
            let _relation = force_relation_for_test(43, Relation::Child { parent: 42 });
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let mock = MockDiscord::start().await;
                    let text = "https://example.test/article";
                    let id = MessageId::new(7);
                    for enabled in [false, true] {
                        if enabled {
                            fixture.reload();
                        }
                        for channel in [ChannelId::new(42), ChannelId::new(43)] {
                            super::dispatch_untrusted_channel_text(
                                &mock.http,
                                channel,
                                text.to_owned(),
                            )
                            .await
                            .unwrap();
                            super::send_channel_message_pinging_only(
                                &mock.http, channel, text, None, None,
                            )
                            .await
                            .unwrap();
                            send_channel_message_with_components(&mock.http, channel, text, vec![])
                                .await
                                .unwrap();
                            edit_channel_message_with_components(
                                &mock.http,
                                channel,
                                id,
                                Some(text),
                                vec![],
                            )
                            .await
                            .unwrap();
                            send_channel_message(&mock.http, channel, text)
                                .await
                                .unwrap();
                            edit_channel_message(&mock.http, channel, id, text)
                                .await
                                .unwrap();
                            let writes = mock.requests_for(channel.get());
                            let latest = &writes[writes.len() - 6..];
                            for (write, method, flags) in [
                                (&latest[0], "POST ", if enabled { 0 } else { 4 }),
                                (&latest[1], "POST ", if enabled { 0 } else { 4 }),
                                (&latest[2], "POST ", 4),
                                (&latest[3], "PATCH ", 4),
                                (&latest[4], "POST ", 4),
                                (&latest[5], "PATCH ", 4),
                            ] {
                                assert!(write.starts_with(method));
                                let payload: serde_json::Value =
                                    serde_json::from_str(write.splitn(3, ' ').nth(2).unwrap())
                                        .unwrap();
                                assert_eq!(payload["content"], text);
                                assert_eq!(payload["flags"], flags, "{write}");
                            }
                        }
                        let channel = ChannelId::new(43);
                        send_notice_with_reference(&mock.http, channel, text, channel, id)
                            .await
                            .unwrap();
                        let notices = mock
                            .requests_for(channel.get())
                            .into_iter()
                            .filter_map(|write| {
                                serde_json::from_str::<serde_json::Value>(
                                    write.splitn(3, ' ').nth(2)?,
                                )
                                .ok()
                            })
                            .filter(|payload| payload["message_reference"]["message_id"] == "7")
                            .collect::<Vec<_>>();
                        assert!(!notices.is_empty());
                        assert!(notices.iter().all(|payload| payload["flags"] == 4));
                        for slash in [
                            serde_json::to_value(text_reply::response()).unwrap(),
                            serde_json::to_value(text_reply::followup()).unwrap(),
                            serde_json::to_value(text_reply::edit()).unwrap(),
                        ] {
                            assert_eq!(slash["flags"], super::NO_LINK_PREVIEWS.bits());
                        }
                    }
                });
        });
    }
}
