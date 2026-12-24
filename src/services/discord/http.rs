use super::outbound::raw_output::request;
use crate::domain::outbound::port::{DispatchMessagePostError, DispatchMessagePostErrorKind};
use adk_runtime::services::channel_roles::config_projection::channel_link_previews_enabled;
pub use adk_runtime::services::discord_http::NO_LINK_PREVIEWS;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use serenity::{
    ChannelId, CreateActionRow, CreateMessage, EditMessage, Message, MessageFlags, MessageId,
};

pub fn link_preview_flags(agent_channel: Option<ChannelId>) -> MessageFlags {
    if agent_channel.is_some_and(channel_link_previews_enabled) {
        MessageFlags::empty()
    } else {
        NO_LINK_PREVIEWS
    }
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
    DispatchMessagePostError::new(kind, detail)
}

pub fn is_unknown_message(error: &serenity::Error) -> bool {
    matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
        if response.status_code.as_u16() == 404 && response.error.code == 10008)
}

#[derive(Debug, thiserror::Error)]
pub(in crate::services::discord) enum RequiredReferenceSendError {
    #[error("Discord rejected the required message reference: {0}")]
    UnknownReference(#[source] serenity::Error),
    #[error(transparent)]
    Other(#[from] serenity::Error),
}

fn is_unknown_required_reference_response(
    status: u16,
    discord_code: isize,
    error_paths: impl IntoIterator<Item = String>,
) -> bool {
    if status == 404 && discord_code == 10008 {
        return true;
    }
    status == 400
        && discord_code == 50035
        && error_paths
            .into_iter()
            .any(|path| path.to_ascii_lowercase().contains("message_reference"))
}

fn classify_required_reference_error(error: serenity::Error) -> RequiredReferenceSendError {
    let unknown = match &error {
        serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
            is_unknown_required_reference_response(
                response.status_code.as_u16(),
                response.error.code,
                response.error.errors.iter().map(|error| error.path.clone()),
            )
        }
        _ => false,
    };
    if unknown {
        RequiredReferenceSendError::UnknownReference(error)
    } else {
        RequiredReferenceSendError::Other(error)
    }
}

pub(in crate::services::discord) fn discord_content_or_zwsp(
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

// This guard covers only the Serenity send/edit builders in this module.
// The outbound-v3 `DiscordGateway` transport does not pass through it.

fn channel_message_builder(
    agent_channel: Option<ChannelId>,
    content: &str,
    reference: Option<(ChannelId, MessageId)>,
    nonce: Option<&str>,
) -> Result<CreateMessage, &'static str> {
    let mut message = text_message(agent_channel)
        .content(discord_content_or_zwsp(content)?)
        .allowed_mentions(relay_allowed_mentions());
    if let Some((reference_channel_id, reference_message_id)) = reference {
        message = message.reference_message((reference_channel_id, reference_message_id));
    }
    if let Some(nonce) = nonce {
        message = message
            .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
            .enforce_nonce(true);
    }
    Ok(message)
}

/// #2839 (relay-stability): mention policy applied wherever a Serenity request
/// builder calls this helper — this module's builders plus the outbound-v3
/// `gateway`, `outbound::transport`, and `outbound::serenity_reference` paths.
/// Call sites that build a request without it are not covered; grep this
/// function's callers rather than assuming a module boundary.
///
/// Relayed agent output regularly contains `@everyone`/`@here` or role mentions
/// (an agent literally echoing "@everyone" in its answer) that must NEVER ping
/// — a single such relay would alert the entire server. With no
/// `allowed_mentions` set, Discord parses and fires ALL mentions in the content
/// by default, so a builder skipping this helper carries a mass-ping hole when
/// the content contains them.
///
/// Suppress @everyone/@here and ALL role mentions unconditionally, while still
/// allowing user mentions so the bot's own intentional requester pings
/// (`<@requester>` — prompt-too-long, escalation) keep working. Tightening the
/// residual agent-echoed user-ping case is deferred to the relay-content path
/// in the delivery-lease consolidation (it must not break directed pings).
use crate::services::message_outbox::mentions::relay_allowed_mentions;

pub async fn send_channel_message(
    http: &serenity::Http,
    channel: ChannelId,
    content: &str,
    carries_body: bool,
) -> serenity::Result<Message> {
    let source = carries_body.then_some(channel);
    let message =
        channel_message_builder(source, content, None, None).map_err(serenity::Error::Other)?;
    request(channel, channel.send_message(http, message)).await
}

/// Preserve the SDK reply's author-ping behavior while applying the relay policy.
pub async fn send_channel_message_reply(
    http: &serenity::Http,
    original: &Message,
    content: impl Into<String>,
) -> serenity::Result<Message> {
    let reply = text_message(None)
        .content(content)
        .reference_message(original)
        .allowed_mentions(relay_allowed_mentions().replied_user(false));
    admitted(original.channel_id.send_message(http, reply)).await
}

pub async fn send_channel_message_pinging_only(
    http: &serenity::Http,
    channel_id: ChannelId,
    content: &str,
    reply_to: Option<MessageId>,
    pinged: Option<serenity::UserId>,
) -> serenity::Result<Message> {
    let reference = reply_to.map(|id| (channel_id, id));
    let message = channel_message_builder(Some(channel_id), content, reference, None)
        .map_err(serenity::Error::Other)?
        .allowed_mentions(serenity::CreateAllowedMentions::new().users(pinged));
    request(channel_id, channel_id.send_message(http, message)).await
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
    let message = match text_flags(&serde_json::to_value(&message)?, agent_channel) {
        Some(flags) => message.flags(flags),
        None => message,
    };
    request(channel_id, channel_id.send_message(http, message)).await
}

/// Send an idempotent create. With `enforce_nonce`, Discord returns the
/// existing message for a recent duplicate nonce and the caller reconciles on
/// that returned message id instead of creating a second physical reply.
pub(in crate::services::discord) async fn send_agent_text(
    http: &serenity::Http,
    channel: ChannelId,
    content: &str,
    reference: Option<(ChannelId, MessageId)>,
    nonce: Option<&str>,
) -> serenity::Result<Message> {
    let message = channel_message_builder(Some(channel), content, reference, nonce)
        .map_err(serenity::Error::Other)?;
    request(channel, channel.send_message(http, message)).await
}

pub(in crate::services::discord) async fn send_notice_with_reference(
    http: &serenity::Http,
    channel: ChannelId,
    content: &str,
    reference_channel: ChannelId,
    message: MessageId,
) -> serenity::Result<Message> {
    let notice = channel_message_builder(None, content, Some((reference_channel, message)), None)
        .map_err(serenity::Error::Other)?;
    request(channel, channel.send_message(http, notice)).await
}

pub(in crate::services::discord) async fn send_channel_message_with_required_reference(
    http: &serenity::Http,
    channel: ChannelId,
    content: &str,
    reference: (ChannelId, MessageId),
    nonce: Option<&str>,
) -> Result<Message, RequiredReferenceSendError> {
    send_agent_text(http, channel, content, Some(reference), nonce)
        .await
        .map_err(classify_required_reference_error)
}

/// Send control components through the ordinary channel request boundary.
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

/// Edit interactive components, preserving the current body when content is absent.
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
    channel: ChannelId,
    id: MessageId,
    content: &str,
    carries_body: bool,
) -> serenity::Result<Message> {
    let edit = channel_edit_builder(Some(content), None).map_err(serenity::Error::Other)?;
    let edit = edit.flags(link_preview_flags(carries_body.then_some(channel)));
    dispatch_edit_payload(http, channel, id, serde_json::to_value(edit)?).await
}

pub async fn channel_message_value(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
) -> serenity::Result<serde_json::Value> {
    use serenity::http::{LightMethod, Request, Route};
    let route = Route::ChannelMessage {
        channel_id,
        message_id,
    };
    admitted(http.fire(Request::new(route, LightMethod::Get))).await
}

pub async fn dispatch_channel_card(
    http: &serenity::Http,
    channel_id: ChannelId,
    card: &impl serde::Serialize,
) -> serenity::Result<Message> {
    let payload = without_link_previews(card)?;
    request(
        channel_id,
        http.send_message(channel_id, Vec::new(), &payload),
    )
    .await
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
    dispatch_edit_payload(http, channel_id, message_id, without_link_previews(edit)?).await
}

async fn dispatch_edit_payload(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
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
    request(
        channel_id,
        http.edit_message(channel_id, message_id, &payload, Vec::new()),
    )
    .await
}

/// Delete a single channel message by id. Errors are propagated; callers
/// that don't care about Discord-side 404s (already deleted) should wrap
/// the call in `let _ =`.
pub async fn delete_channel_message(
    http: &serenity::Http,
    channel_id: ChannelId,
    message_id: MessageId,
) -> serenity::Result<()> {
    request(channel_id, channel_id.delete_message(http, message_id)).await
}

#[cfg(test)]
mod tests {
    use super::{
        DISCORD_CONTENT_HARD_CAP_UNITS, DISCORD_CONTENT_LIMIT_ERROR,
        DISCORD_EMPTY_MESSAGE_SENTINEL, channel_edit_builder, channel_message_builder,
        discord_content_or_zwsp, edit_channel_message, edit_channel_message_with_components,
        is_unknown_required_reference_response, send_agent_text, send_channel_message,
        send_channel_message_with_components, send_notice_with_reference,
    };
    use crate::domain::message_split::DISCORD_MSG_LIMIT;
    use crate::services::discord::formatting::{discord_message_units, needs_multiple_messages};
    use crate::services::message_outbox::mentions::relay_allowed_mentions;
    use poise::serenity_prelude::{
        ChannelId, CreateActionRow, CreateButton, EditMessage, HttpBuilder, MessageId,
    };

    #[test]
    fn discord_content_or_zwsp_replaces_empty_content() {
        assert_eq!(
            discord_content_or_zwsp("").unwrap(),
            DISCORD_EMPTY_MESSAGE_SENTINEL
        );
        assert_eq!(discord_content_or_zwsp("hello").unwrap(), "hello");
        assert_eq!(DISCORD_CONTENT_HARD_CAP_UNITS, DISCORD_MSG_LIMIT);

        let exact = "x".repeat(DISCORD_MSG_LIMIT);
        let overflow = format!("{exact}x");
        assert_eq!(discord_message_units(&exact), DISCORD_MSG_LIMIT);
        assert_eq!(discord_message_units(&overflow), DISCORD_MSG_LIMIT + 1);
        assert!(channel_message_builder(None, &exact, None, None).is_ok());
        assert!(channel_message_builder(None, &overflow, None, None).is_err());
        assert!(!needs_multiple_messages(&exact));
        assert!(needs_multiple_messages(&overflow));
    }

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
                (
                    "send",
                    send_channel_message(&http, channel, &content, false).await,
                ),
                (
                    "send with nonce",
                    send_agent_text(&http, channel, &content, None, Some("nonce")).await,
                ),
                (
                    "send with reference",
                    send_notice_with_reference(&http, channel, &content, channel, message).await,
                ),
                (
                    "send with reference and nonce",
                    send_agent_text(
                        &http,
                        channel,
                        &content,
                        Some((channel, message)),
                        Some("nonce"),
                    )
                    .await,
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
                    edit_channel_message(&http, channel, message, &content, false).await,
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
        original.id = MessageId::new(90_062);
        original.channel_id = ChannelId::new(4_055);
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
        // #2839: agent output echoing "@everyone"/"@here"/role mentions must
        // never ping; intentional bot user pings (<@requester>) must still fire.
        // Discord encodes the "allow all of a kind" toggles in the `parse` array.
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

    #[test]
    fn required_reference_classifier_is_structured_and_narrow() {
        assert!(is_unknown_required_reference_response(
            400,
            50035,
            ["message_reference.message_id".to_string()],
        ));
        assert!(is_unknown_required_reference_response(
            404,
            10008,
            std::iter::empty(),
        ));
        assert!(!is_unknown_required_reference_response(
            400,
            50035,
            ["content".to_string()],
        ));
        assert!(!is_unknown_required_reference_response(
            429,
            0,
            ["message_reference.message_id".to_string()],
        ));
    }

    #[test]
    fn required_reference_nonce_builder_enforces_discord_reconciliation() {
        let channel = ChannelId::new(4_055);
        let reference = MessageId::new(90_062);
        let value = serde_json::to_value(
            channel_message_builder(
                None,
                "reply",
                Some((channel, reference)),
                Some("adktr01255500000250000000"),
            )
            .expect("reply builder"),
        )
        .expect("serialize create-message payload");
        assert_eq!(
            value.get("nonce").and_then(serde_json::Value::as_str),
            Some("adktr01255500000250000000")
        );
        assert_eq!(
            value
                .get("enforce_nonce")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(
            value.get("message_reference").is_some(),
            "idempotent reply must retain its required card reference"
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
            assert!(
                matches!(
                    super::classify_required_reference_error(error),
                    super::RequiredReferenceSendError::Other(super::serenity::Error::Http(_))
                ),
                "an ordinary HTTP rejection must not become an unknown-reference error"
            );
        }
    }

    #[test]
    fn agent_text_create_and_edit_follow_live_parent_but_controls_do_not() {
        use crate::config::snapshot_reader_support::{Fixture, isolated};
        use crate::services::discord::formatting::text_reply;
        use crate::services::discord::test_fixtures::discord_http::MockDiscord;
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
                            super::send_channel_message(&mock.http, channel, text, true)
                                .await
                                .unwrap();
                            super::edit_channel_message(&mock.http, channel, id, text, true)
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
                            send_channel_message(&mock.http, channel, text, false)
                                .await
                                .unwrap();
                            edit_channel_message(&mock.http, channel, id, text, false)
                                .await
                                .unwrap();
                            let writes = mock.requests_for(channel.get());
                            let latest = &writes[writes.len() - 6..];
                            for (write, method, flags) in [
                                (&latest[0], "POST ", if enabled { 0 } else { 4 }),
                                (&latest[1], "PATCH ", if enabled { 0 } else { 4 }),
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
