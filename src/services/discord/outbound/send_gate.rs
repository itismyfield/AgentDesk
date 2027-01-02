use super::super::ids;
use crate::domain::ids::ChannelId;
use adk_runtime::services::discord_http::admitted;
use poise::serenity_prelude as serenity;
use sqlx::PgPool;

use super::manual_delivery::{
    ManualNotification, ManualOutboundDeliveryId, ResolvedManualMessage,
    SerenityManualOutboundClient, post_status, send_authorized_manual_message,
};
use super::send_target::{
    SendTargetResolutionError, resolve_send_target_channel_id_with_backends,
    routine_thread_parent_hint,
};
use super::{bot_http, channel::timed_channel_read, shared_outbound_deduper};
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::provider::ProviderKind;
use crate::services::chat::status::HealthRegistry;

use crate::services::message_outbox::source_registry::{SendCallerClass, validate_send_source_for};

use super::manual_delivery::TextStyle;
pub(super) fn production_manual_outbound_client(
    http: std::sync::Arc<serenity::Http>,
) -> SerenityManualOutboundClient {
    SerenityManualOutboundClient {
        http,
        style: TextStyle::Text(false),
        slots: None,
        preview_parent: None,
        handoff: None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct ManualOutboundOptions {
    pub handoff: Option<super::manual_delivery::HandoffPost>,
    pub command_audit_actor: Option<crate::services::chat::command_audit::CommandActor>,
    pub allow_unbound_internal_channel: bool,
    pub trusted_internal_outbox: bool,
    pub channel_owner_provider: Option<ProviderKind>,
    pub record_transcript: bool,
    pub transcript_source_label: Option<String>,
}

pub async fn resolve_manual_bot_http(
    registry: &HealthRegistry,
    bot: &str,
    channel_id: ChannelId,
    options: &ManualOutboundOptions,
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    if let Some(provider) = options.channel_owner_provider.as_ref() {
        return provider_http(registry, provider, channel_id)
            .await
            .map_err(|error| ("503 Service Unavailable", error));
    }
    bot_http::clients(registry).resolve_bot_http(bot).await
}

pub async fn post_stored_notice(
    http: std::sync::Arc<serenity::Http>,
    channel_id: u64,
    content: &str,
    nonce: &str,
    quiet: bool,
    title: Option<&str>,
) -> Result<String, (&'static str, String)> {
    let title =
        title.filter(|_| crate::domain::message_split::discord_message_units(content) <= 2000);
    super::manual_delivery::post_with_stored_nonce(
        &SerenityManualOutboundClient {
            style: TextStyle::new(quiet, title),
            ..production_manual_outbound_client(http)
        },
        ChannelId::new(channel_id),
        content,
        nonce,
    )
    .await
}

pub async fn mailbox_receipt(
    http: std::sync::Arc<serenity::Http>,
    (channel, bot): (u64, u64),
    content: &str,
    nonce: &str,
    started: Option<chrono::DateTime<chrono::Utc>>,
    title: Option<&str>,
    reply_to: Option<u64>,
) -> Result<String, (&'static str, String)> {
    use super::super::cards::nonce_retry_allowed;
    let Some(start) = started.filter(|t| !nonce_retry_allowed(*t, chrono::Utc::now())) else {
        if let Some(origin) = reply_to {
            use super::super::http;
            let channel = ChannelId::new(channel);
            let message = http::outbound_text(
                content,
                http::link_preview_flags(Some(channel)),
                Some((channel, crate::domain::ids::MessageId::new(origin))),
                true,
                Some(nonce),
            );
            return http::dispatch_channel_message_with_policy(
                &http,
                channel,
                message,
                true,
                Some(channel),
            )
            .await
            .map(|message| message.id.get().to_string())
            .map_err(|error| {
                let error = http::classify_discord_post_error(error);
                (
                    post_status(&error, "503 Service Unavailable"),
                    error.to_string(),
                )
            });
        }
        return post_stored_notice(http, channel, content, nonce, true, title).await;
    };
    mailbox_seen_receipt(&http, (channel, bot), content, nonce, start).await
}

fn external_log_card(
    content: &str,
    nonce: &str,
    title: &str,
) -> (serde_json::Value, String, Option<Vec<u8>>) {
    use crate::domain::outbound::alert_origin::{encode_origin_marker, mailbox_content};
    use crate::services::chat::{cards::content_hash, discord_a2ui::DiscordMessage};
    use serde_json::json;
    let units = content.encode_utf16().count();
    let heading = if units > 400 {
        format!("{title}\n{}", content.chars().take(200).collect::<String>())
    } else {
        title.to_owned()
    };
    let header = format!(
        "{}{}",
        mailbox_content(&heading, nonce),
        encode_origin_marker(&content_hash(content))
    );
    let (body, bytes) = if units > 2000 {
        (
            json!({"type":13,"file":{"url":"attachment://external-log.txt"}}),
            Some(content.as_bytes().to_vec()),
        )
    } else {
        (json!({"type":10,"content":content}), None)
    };
    let body = if units > 400 {
        json!({"type":24,"items":[super::manual_delivery::folded_item("전문 보기",body)]})
    } else {
        body
    };
    let mut card = json!(DiscordMessage::container(
        vec![json!({"type":10,"content":header}), body],
        json!({"parse":[]})
    ));
    card["nonce"] = json!(nonce);
    card["enforce_nonce"] = json!(true);
    (card, header, bytes)
}

pub async fn mailbox_external_log_receipt(
    http: std::sync::Arc<serenity::Http>,
    (channel, bot): (u64, u64),
    content: &str,
    nonce: &str,
    started: Option<chrono::DateTime<chrono::Utc>>,
    title: &str,
) -> Result<String, (&'static str, String)> {
    use super::super::{cards::nonce_retry_allowed, http as discord_http};
    let (card, header, bytes) = external_log_card(content, nonce, title);
    if let Some(start) = started.filter(|t| !nonce_retry_allowed(*t, chrono::Utc::now())) {
        return mailbox_seen_receipt(&http, (channel, bot), &header, nonce, start).await;
    }
    let failed = || {
        (
            "503 Service Unavailable",
            "external log post failed".to_owned(),
        )
    };
    let recipient = ChannelId::new(channel);
    let message: serde_json::Value = if let Some(bytes) = bytes {
        discord_http::dispatch_channel_files(
            &http,
            recipient,
            card,
            vec![("external-log.txt".to_owned(), bytes, "text/plain")],
        )
        .await
        .map_err(|_| failed())?
    } else {
        let request = discord_http::post_request(recipient)
            .body(Some(serde_json::to_vec(&card).map_err(|_| failed())?));
        super::rest::discord_json(&http, request, "post")
            .await
            .map_err(|error| {
                let error = discord_http::classify_discord_post_error(error);
                (
                    post_status(&error, "503 Service Unavailable"),
                    "external log post failed".to_owned(),
                )
            })?
    };
    let id = |value: &serde_json::Value| {
        value
            .as_str()
            .and_then(|x| x.parse::<u64>().ok())
            .filter(|x| *x != 0)
    };
    if id(&message["channel_id"]) != Some(channel) || id(&message["author"]["id"]) != Some(bot) {
        return Err(failed());
    }
    id(&message["id"])
        .map(|id| id.to_string())
        .ok_or_else(failed)
}

pub async fn mailbox_seen_receipt(
    http: &serenity::Http,
    (channel, bot): (u64, u64),
    content: &str,
    nonce: &str,
    start: chrono::DateTime<chrono::Utc>,
) -> Result<String, (&'static str, String)> {
    use super::super::cards::{CardPostReconcile, content_hash, gateway::reconcile_post};
    let legacy = crate::domain::outbound::alert_origin::legacy_mailbox_content(content);
    match reconcile_post(
        http,
        channel,
        nonce,
        Some(bot),
        &[&content_hash(content), &content_hash(&legacy)],
        start,
    )
    .await
    {
        CardPostReconcile::Found(id) => Ok(id.to_string()),
        CardPostReconcile::Missing(reason)
        | CardPostReconcile::Ambiguous(reason)
        | CardPostReconcile::Transient(reason) => Err(("503 Service Unavailable", reason)),
        CardPostReconcile::Permanent(reason) => Err(("422 Unprocessable Entity", reason)),
    }
}

pub async fn resolve_original_bot_http(
    registry: &HealthRegistry,
    target: (u64, u64, u64),
    dedicated: bool,
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    original_with_parent(registry, target, dedicated, None).await
}

pub async fn original_with_parent(
    registry: &HealthRegistry,
    target: (u64, u64, u64),
    dedicated: bool,
    parent: Option<u64>,
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    original_destination(
        registry,
        target,
        dedicated,
        parent,
        serenity::ChannelType::Text,
    )
    .await
}

pub(crate) async fn original_voice_room(
    registry: &HealthRegistry,
    target: (u64, u64, u64),
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    original_destination(registry, target, false, None, serenity::ChannelType::Voice).await
}

async fn original_destination(
    registry: &HealthRegistry,
    (channel, guild, bot): (u64, u64, u64),
    dedicated: bool,
    parent: Option<u64>,
    kind: serenity::ChannelType,
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    let unavailable = |reason: &str| ("503 Service Unavailable", reason.to_owned());
    let refused = |reason: &str| ("422 Unprocessable Entity", reason.to_owned());
    if channel == 0 || guild == 0 || bot == 0 {
        return Err(refused("invalid mailbox destination"));
    }
    let channel = ChannelId::new(channel);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        use futures::{FutureExt, future::select_ok};

        let provider = async {
            if dedicated {
                return Err(());
            }
            for (_, shared) in registry.unbound_runtime_snapshot().await.entries {
                let Some(http) = bot_http::bot(&shared.http) else {
                    continue;
                };
                let cached = bot_http::context(&shared.http);
                let matches = if let Some(ctx) = cached {
                    ctx.cache.current_user().id.get() == bot
                } else {
                    admitted(http.get_current_user())
                        .await
                        .is_ok_and(|user| user.id.get() == bot)
                };
                if matches {
                    return Ok(http);
                }
            }
            Err(())
        };
        let named = async {
            bot_http::clients(registry)
                .original_reply_http(bot)
                .await
                .ok_or(())
        };
        let (http, _) = select_ok([named.boxed(), provider.boxed()])
            .await
            .map_err(|()| unavailable("original mailbox bot unavailable"))?;
        match admitted(ids::sdk_channel(channel).to_channel(&http)).await {
            Ok(serenity::Channel::Guild(verified))
                if ids::channel_id(verified.id) == channel
                    && verified.guild_id.get() == guild
                    && match parent {
                        Some(id) => {
                            !dedicated
                                && matches!(
                                    verified.kind,
                                    serenity::ChannelType::PublicThread
                                        | serenity::ChannelType::PrivateThread
                                )
                                && verified.parent_id.map(|p| p.get()) == Some(id)
                        }
                        None => verified.kind == kind,
                    }
                    && (!dedicated
                        || super::super::settings::direct_role_binding(
                            channel,
                            Some(&verified.name),
                        )
                        .is_none()) =>
            {
                Ok(http)
            }
            Ok(_) => Err(refused("mailbox guild, channel type or role mismatch")),
            Err(error) => {
                let error = super::super::http::classify_discord_post_error(error);
                let status = post_status(&error, "503 Service Unavailable");
                Err((status, error.to_string()))
            }
        }
    })
    .await
    .map_err(|_| unavailable("mailbox destination lookup timed out"))?
}

pub use crate::services::chat::handoff::{ManualDeliveryAttempt, ManualSend};
pub async fn attempt_manual_delivery<'a>(
    registry: &HealthRegistry,
    pg_pool: Option<&PgPool>,
    (target, content, source, bot): (&'a str, &'a str, &'a str, &'a str),
    (summary, delivery_id): (Option<&'a str>, Option<ManualOutboundDeliveryId<'a>>),
    options: ManualOutboundOptions,
) -> ManualDeliveryAttempt {
    let text = (target, content, source, bot);
    let caller = SendCallerClass::LoopbackInternal;
    send_manual_message(
        registry,
        pg_pool,
        text,
        (summary, delivery_id),
        options,
        caller,
    )
    .await
    .attempt()
}

fn rejects_untrusted_message_outbox_delivery_id(
    delivery_id: Option<ManualOutboundDeliveryId<'_>>,
    trusted_internal_outbox_path: bool,
) -> bool {
    !trusted_internal_outbox_path
        && delivery_id.is_some_and(|delivery_id| {
            delivery_id
                .correlation_id
                .trim_start()
                .starts_with("message_outbox:")
        })
}

async fn authorize_manual_send(
    registry: &HealthRegistry,
    pg_pool: Option<&PgPool>,
    (target, content, source, bot): (&str, &str, &str, &str),
    delivery_id: Option<ManualOutboundDeliveryId<'_>>,
    options: &ManualOutboundOptions,
    caller_class: SendCallerClass,
) -> Result<(ChannelId, Option<ChannelId>), (&'static str, String)> {
    if rejects_untrusted_message_outbox_delivery_id(delivery_id, options.trusted_internal_outbox) {
        return Err((
            "400 Bad Request",
            serde_json::json!({
                "ok": false,
                "error": "delivery_id correlation namespace is reserved"
            })
            .to_string(),
        ));
    }
    if content.is_empty() {
        return Err((
            "400 Bad Request",
            r#"{"ok":false,"error":"content is required"}"#.to_string(),
        ));
    }

    let channel_id_raw = resolve_send_target_channel_id_with_backends(pg_pool, target)
        .await
        .map_err(|error| {
            use SendTargetResolutionError::{BadRequest, Internal, NotFound};
            let (status, message) = match &error {
                BadRequest(message) => ("400 Bad Request", *message),
                NotFound(message) => ("404 Not Found", message.as_str()),
                Internal(message) => ("500 Internal Server Error", message.as_str()),
            };
            (
                status,
                serde_json::json!({"ok": false, "error": message}).to_string(),
            )
        })?;

    let channel_id = ChannelId::new(channel_id_raw);

    if !is_allowed_send_source_for(source, caller_class) {
        tracing::warn!(
            source,
            bot,
            caller_class = ?caller_class,
            "/api/discord/send rejected: source label not allowed for caller class"
        );
        return Err((
            "403 Forbidden",
            r#"{"ok":false,"error":"source not allowed for this caller"}"#.to_string(),
        ));
    }

    let mut preview_parent = None;
    if crate::services::chat::settings::direct_role_binding(channel_id, None).is_none() {
        let routine_parent_hint = routine_thread_parent_hint(pg_pool, channel_id).await;
        let mut authorized = false;
        let mut target_channel_accessible = false;
        let mut discord_parent = None;
        let retry_routine_preflight = options.trusted_internal_outbox
            && source == "routine-runtime"
            && delivery_id.is_some_and(|id| {
                id.correlation_id
                    .starts_with("message_outbox:routine-runtime:routine_input:")
            });
        let mut target_read_error = None;
        let http = resolve_manual_bot_http(registry, bot, channel_id, options).await;
        if let Ok(http) = &http {
            match timed_channel_read(http, channel_id, "send_http_target").await {
                Err(error) => {
                    let error = super::super::http::classify_discord_post_error(error);
                    target_read_error = Some(post_status(&error, "503 Service Unavailable"));
                }
                Ok(channel) => {
                    if matches!(&channel, serenity::Channel::Private(_)) {
                        return Err((
                            "403 Forbidden",
                            r#"{"ok":false,"error":"channel not in role-map"}"#.to_string(),
                        ));
                    }
                    target_channel_accessible = true;
                    let guild = channel.guild();
                    authorized = crate::services::chat::settings::direct_role_binding(
                        channel_id,
                        guild.as_ref().map(|target| target.name.as_str()),
                    )
                    .is_some();
                    discord_parent = guild
                        .and_then(|target| target.parent_id)
                        .map(ids::channel_id);
                    if let (Some(actual), Some(expected)) = (discord_parent, routine_parent_hint)
                        && actual != expected
                    {
                        tracing::warn!(
                            target_channel_id = channel_id.get(),
                            actual_parent_id = actual.get(),
                            expected_parent_id = expected.get(),
                            "routine thread parent hint did not match Discord parent"
                        );
                    }
                }
            }
        }
        let parent_name = match (
            discord_parent.or(routine_parent_hint.filter(|_| !authorized)),
            &http,
        ) {
            (Some(parent), Ok(http)) => match timed_channel_read(http, parent, "send_http_parent")
                .await
            {
                Ok(value) => value.guild().map(|guild| guild.name),
                Err(error) => {
                    let error = super::super::http::classify_discord_post_error(error);
                    target_read_error.get_or_insert(post_status(&error, "503 Service Unavailable"));
                    None
                }
            },
            _ => None,
        };
        if let Some(parent) = discord_parent {
            authorized |= crate::services::chat::settings::direct_role_binding(
                parent,
                parent_name.as_deref(),
            )
            .is_some();
        } else if !authorized
            && routine_hint_authorizes(discord_parent, routine_parent_hint, parent_name.as_deref())
        {
            preview_parent = routine_parent_hint;
            authorized = true;
        }
        if !authorized
            && options.allow_unbound_internal_channel
            && is_allowed_send_source_for(source, caller_class)
            && target.trim_start().starts_with("channel:")
            && target_channel_accessible
        {
            authorized = true;
            tracing::warn!(
                target_channel_id = channel_id.get(),
                source,
                bot,
                "allowing trusted internal Discord relay to unbound but accessible channel"
            );
        }
        if !authorized {
            if retry_routine_preflight && let Err(unavailable) = http {
                return Err(unavailable);
            }
            if let Some(status) = target_read_error {
                return Err((status, serde_json::json!({"ok":false,"error":"target channel metadata could not be read"}).to_string()));
            }
            return Err((
                "403 Forbidden",
                r#"{"ok":false,"error":"channel not in role-map"}"#.to_string(),
            ));
        }
    }

    Ok((channel_id, preview_parent))
}

pub async fn send_manual_message<'a>(
    registry: &HealthRegistry,
    pg_pool: Option<&PgPool>,
    (target, content, source, bot): (&'a str, &'a str, &'a str, &'a str),
    (mut summary, delivery_id): (Option<&'a str>, Option<ManualOutboundDeliveryId<'a>>),
    mut options: ManualOutboundOptions,
    caller: SendCallerClass,
) -> ManualSend {
    let bot = UtilityBotRole::canonical_alias(bot);
    let text = (target, content, source, bot);
    let authorized =
        authorize_manual_send(registry, pg_pool, text, delivery_id, &options, caller).await;
    let (channel_id, preview_parent) = match authorized {
        Ok(authorized) => authorized,
        Err((status, body)) => return ManualSend::BeforePost(status, body),
    };
    let http = match resolve_manual_bot_http(registry, bot, channel_id, &options).await {
        Ok(http) => http,
        Err((status, body)) => return ManualSend::BotUnavailable(status, body),
    };
    let title = if options.trusted_internal_outbox {
        summary.take()
    } else {
        None
    };
    let outbound_client = SerenityManualOutboundClient {
        style: TextStyle::new(false, title),
        slots: Some(bot_http::clients(registry).api_timestamps.clone()),
        preview_parent,
        handoff: options.handoff.take(),
        ..production_manual_outbound_client(http)
    };
    send_authorized_manual_message(
        &outbound_client,
        shared_outbound_deduper(),
        ResolvedManualMessage {
            channel_id_raw: channel_id.get(),
            target,
            pg_pool,
            record_transcript: options.record_transcript,
            transcript_source_label: options.transcript_source_label.as_deref(),
            notification: ManualNotification {
                channel_id: &channel_id.to_string(),
                content,
                bot,
                source,
                summary,
                delivery_id,
                routine_nonce_enabled: false,
            },
        },
        &options,
    )
    .await
}

pub fn is_allowed_send_source_for(source: &str, caller: SendCallerClass) -> bool {
    validate_send_source_for(source, caller).is_ok()
}

fn routine_hint_authorizes(
    discord_parent: Option<ChannelId>,
    routine_parent_hint: Option<ChannelId>,
    hint_name: Option<&str>,
) -> bool {
    discord_parent.is_none()
        && routine_parent_hint.is_some_and(|parent| {
            crate::services::chat::settings::direct_role_binding(parent, hint_name).is_some()
        })
}

pub async fn provider_http(
    registry: &HealthRegistry,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<std::sync::Arc<serenity::Http>, String> {
    let shared = registry
        .shared_for_provider_on_channel(provider, channel)
        .await
        .ok_or_else(|| {
            format!(
                "channel provider runtime unavailable or ambiguous: {} on {channel}",
                provider.as_str()
            )
        })?;
    bot_http::bot(&shared.http)
        .ok_or_else(|| "channel provider credentials unavailable".to_string())
}

#[cfg(test)]
mod send_source_tests {

    #[test]
    fn external_call_log_card_folds_or_attaches_the_complete_text_without_mentions() {
        let short = "질문\n@everyone *문장* 🐱";
        let medium = short.repeat(30);
        let long = short.repeat(200);
        let (card, header, file) = super::external_log_card(short, "ra_test0", "외부 질문");
        assert_eq!(card["allowed_mentions"]["parse"], serde_json::json!([]));
        assert_eq!(card["nonce"], "ra_test0");
        assert_eq!(card["enforce_nonce"], true);
        assert_eq!(card["components"][0]["components"][0]["content"], header);
        assert_eq!(card["components"][0]["components"][1]["content"], short);
        assert!(file.is_none());
        let (folded, marked, file) = super::external_log_card(&medium, "ra_test0", "외부 답변");
        let item = &folded["components"][0]["components"][1]["items"][0];
        assert_eq!(item["expanded"], false);
        assert_eq!(item["components"][0]["content"], medium);
        assert!(file.is_none());
        assert_ne!(
            marked,
            super::external_log_card(&(medium.clone() + "!"), "ra_test0", "외부 답변").1
        );
        let (attached, _, file) = super::external_log_card(&long, "ra_test0", "외부 질문");
        let item = &attached["components"][0]["components"][1]["items"][0];
        assert_eq!(
            item["components"][0]["file"]["url"],
            "attachment://external-log.txt"
        );
        assert_eq!(file.as_deref(), Some(long.as_bytes()));
    }

    use super::{
        is_allowed_send_source_for, rejects_untrusted_message_outbox_delivery_id,
        routine_hint_authorizes,
    };
    use crate::services::message_outbox::source_registry::SendCallerClass;

    #[cfg(unix)]
    #[tokio::test]
    async fn expired_mailbox_retry_recovers_the_posted_notice_card() {
        use crate::services::chat::terminal::relay_e2e::discord_mock as discord;
        let mock = discord::DiscordMockState::new();
        let text = crate::domain::outbound::alert_origin::mailbox_content(
            "접수 여부를 몰라 자동으로 다시 보내지 않아요.",
            "n1",
        );
        let mut message = discord::history_message_json(42, "", true);
        message["embeds"] = serde_json::json!([{
            "type":"rich", "title":"접수 확인", "color":0x3498DB, "description":text
        }]);
        mock.seed_history_message(message);
        let long = "외부 질문 확인용 내용\n".repeat(240);
        let (card, _, _) = super::external_log_card(&long, "ra_fixture0", "외부 질문");
        let mut message = discord::history_message_json(43, "", true);
        message["components"] = card["components"].clone();
        message["flags"] = card["flags"].clone();
        message["nonce"] = card["nonce"].clone();
        mock.seed_history_message(message);
        let (proxy, gateway, server) = discord::start(mock.clone()).await;
        let ctx = discord::serenity_context(proxy, gateway).await;
        let result = super::mailbox_receipt(
            ctx.http.clone(),
            (discord::CHANNEL_ID, discord::BOT_ID),
            &text,
            "n1",
            Some(chrono::DateTime::UNIX_EPOCH),
            Some(crate::services::turn_summary_line::UNCONFIRMED_TITLE),
            None,
        )
        .await;
        assert_eq!(result, Ok("42".to_owned()));
        for _ in 0..2 {
            assert_eq!(
                super::mailbox_external_log_receipt(
                    ctx.http.clone(),
                    (discord::CHANNEL_ID, discord::BOT_ID),
                    &long,
                    "ra_fixture0",
                    Some(chrono::DateTime::UNIX_EPOCH),
                    "외부 질문"
                )
                .await,
                Ok("43".to_owned())
            );
        }
        assert!(mock.channel_posts.lock().unwrap().is_empty());
        server.abort();
    }

    #[test]
    fn reserved_gate_requires_explicit_outbox_authority_and_preserves_other_delivery() {
        let other = super::ManualOutboundDeliveryId {
            correlation_id: "manual:9000:utterance",
            semantic_event_id: "deliver:1",
        };
        let outbox = super::ManualOutboundDeliveryId {
            correlation_id: "message_outbox:headless_turn:terminal:session-a",
            semantic_event_id: "message_outbox:41:deliver",
        };

        assert!(!rejects_untrusted_message_outbox_delivery_id(
            Some(other),
            false
        ));
        assert!(rejects_untrusted_message_outbox_delivery_id(
            Some(outbox),
            false
        ));
        let unbound_only = super::ManualOutboundOptions {
            allow_unbound_internal_channel: true,
            ..Default::default()
        };
        assert!(rejects_untrusted_message_outbox_delivery_id(
            Some(outbox),
            unbound_only.trusted_internal_outbox,
        ));
        let trusted_outbox = super::ManualOutboundOptions {
            trusted_internal_outbox: true,
            ..Default::default()
        };
        assert!(!rejects_untrusted_message_outbox_delivery_id(
            Some(outbox),
            trusted_outbox.trusted_internal_outbox,
        ));
    }

    #[test]
    fn dashboard_cannot_impersonate_system_or_headless_turn() {
        assert!(!is_allowed_send_source_for(
            "system",
            SendCallerClass::Dashboard
        ));
        assert!(!is_allowed_send_source_for(
            "headless_turn",
            SendCallerClass::Dashboard
        ));
        assert!(!is_allowed_send_source_for(
            "auto-queue",
            SendCallerClass::Dashboard
        ));
    }

    #[test]
    fn unknown_caller_class_only_allows_known_agents() {
        assert!(!is_allowed_send_source_for(
            "system",
            SendCallerClass::Unknown
        ));
        assert!(!is_allowed_send_source_for(
            "dashboard",
            SendCallerClass::Unknown
        ));
    }

    #[test]
    fn routine_thread_without_discord_parent_uses_mapped_routine_parent() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::tempdir().unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        std::fs::create_dir_all(temp.path().join("config")).unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        std::fs::write(
            temp.path().join("config/agentdesk.yaml"),
            r#"
server: {}
agents:
  - id: project-agentdesk
    name: AgentDesk
    provider: claude
    channels:
      claude:
        id: "123"
        prompt_file: "/tmp/project-agentdesk.md"
        workspace: "/tmp"
  - id: routine-agent
    name: Routine
    provider: codex
    channels:
      codex: {name: "routine-parent"}
"#,
        )
        .unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        let _config =
            crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        let mapped = super::ChannelId::new(123);
        let unmapped = super::ChannelId::new(999);

        assert!(routine_hint_authorizes(None, Some(mapped), None));
        assert!(routine_hint_authorizes(
            None,
            Some(unmapped),
            Some("routine-parent")
        ));
        assert!(!routine_hint_authorizes(
            None,
            Some(unmapped),
            Some("other")
        ));
        assert!(!routine_hint_authorizes(None, None, Some("routine-parent")));
        assert!(!routine_hint_authorizes(Some(unmapped), Some(mapped), None));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::chat::outbound) mod wire_support {
    use super::*;
    use axum::{
        Json, Router,
        body::Body,
        extract::State,
        http::{Request, StatusCode},
        response::{IntoResponse, Response},
        routing::any,
    };
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    pub(in crate::services::chat::outbound) type WirePayload = (Value, Vec<u8>);
    pub(in crate::services::chat::outbound) const CHANNEL_ID: u64 = 7001;
    const BOT_ID: u64 = 8002;

    fn discord_user_json() -> Value {
        json!({
            "id": BOT_ID.to_string(),
            "username": "nonce-test-bot",
            "discriminator": "0001",
            "global_name": null,
            "avatar": null,
            "bot": true,
            "system": false,
            "mfa_enabled": false,
            "banner": null,
            "accent_color": null,
            "locale": "en-US",
            "verified": true,
            "email": null,
            "flags": 0,
            "premium_type": 0,
            "public_flags": 0,
            "member": null,
            "primary_guild": null,
            "avatar_decoration_data": null,
            "collectibles": null
        })
    }

    pub(in crate::services::chat::outbound) fn discord_message_json(
        id: u64,
        content: &str,
    ) -> Value {
        json!({
            "id": id.to_string(),
            "channel_id": CHANNEL_ID.to_string(),
            "author": discord_user_json(),
            "content": content,
            "timestamp": "2026-08-24T00:00:00.000000+00:00",
            "edited_timestamp": null,
            "tts": false,
            "mention_everyone": false,
            "mentions": [],
            "mention_roles": [],
            "mention_channels": [],
            "attachments": [],
            "embeds": [],
            "reactions": [],
            "nonce": null,
            "pinned": false,
            "webhook_id": null,
            "type": 0,
            "activity": null,
            "application": null,
            "application_id": null,
            "message_reference": null,
            "flags": 0,
            "referenced_message": null,
            "message_snapshots": [],
            "interaction": null,
            "interaction_metadata": null,
            "thread": null,
            "components": [],
            "sticker_items": [],
            "position": null,
            "role_subscription_data": null,
            "guild_id": null,
            "member": null,
            "poll": null
        })
    }

    #[derive(Clone, Default)]
    pub(in crate::services::chat::outbound) struct Wire {
        pub(in crate::services::chat::outbound) payloads: Arc<Mutex<Vec<WirePayload>>>,
        pub(in crate::services::chat::outbound) messages: Arc<Mutex<BTreeMap<String, u64>>>,
        pub(in crate::services::chat::outbound) lose_next_receipt:
            Arc<std::sync::atomic::AtomicBool>,
    }

    async fn rest(State(state): State<Wire>, req: Request<Body>) -> Response {
        if req.method() != axum::http::Method::POST
            || req.uri().path() != "/api/v10/channels/7001/messages"
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        let content_type = req
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let body = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec();
        let payload = if content_type.starts_with("multipart/") {
            let text = String::from_utf8_lossy(&body);
            let part = text
                .find("name=\"payload_json\"")
                .expect("multipart payload JSON part");
            let start = part + text[part..].find("\r\n\r\n").unwrap() + 4;
            let end = start + text[start..].find("\r\n--").unwrap();
            serde_json::from_str::<Value>(&text[start..end]).unwrap()
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        let nonce = payload
            .get("nonce")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let content = payload["content"].as_str().unwrap_or("").to_owned();
        let id = {
            let mut messages = state.messages.lock().unwrap();
            let next = 9000 + messages.len() as u64;
            let key = if payload["enforce_nonce"] == true {
                nonce.unwrap()
            } else {
                format!("unprotected-{next}")
            };
            *messages.entry(key).or_insert(next)
        };
        state.payloads.lock().unwrap().push((payload, body));
        if state
            .lose_next_receipt
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"code":0,"message":"receipt lost after acceptance"})),
            )
                .into_response();
        }
        (StatusCode::OK, Json(discord_message_json(id, &content))).into_response()
    }

    pub(in crate::services::chat::outbound) async fn client() -> (
        Wire,
        SerenityManualOutboundClient,
        tokio::task::JoinHandle<()>,
    ) {
        let state = Wire::default();
        let app = Router::new().fallback(any(rest)).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = Arc::new(
            serenity::all::HttpBuilder::new("test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        (state, super::production_manual_outbound_client(http), task)
    }
}
