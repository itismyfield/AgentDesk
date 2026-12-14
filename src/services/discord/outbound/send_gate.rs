//! Extracted from `services::discord::health` (#3038 Phase A) — verbatim
//! move; behavior unchanged. The `/api/discord/send` authorization ladder
//! (content → target → source label → role-map binding → bot resolution;
//! #2047 Findings 7/9/10) and the caller-class source-label gate.

use poise::serenity_prelude as serenity;
use serenity::ChannelId;
use sqlx::PgPool;

use super::bot_http::resolve_bot_http;
use super::manual_delivery::{
    ManualNotification, ManualOutboundDeliveryId, ResolvedManualMessage,
    SerenityManualOutboundClient, send_authorized_manual_message,
};
use super::send_target::{
    SendTargetResolutionError, resolve_send_target_channel_id_with_backends,
    routine_thread_parent_hint,
};
use crate::services::discord::outbound::shared_outbound_deduper;
use crate::services::discord::session_notice::ChannelRuntimeHttp;
use crate::services::discord::shared_state::health_ports::RuntimeHealth;
use crate::services::provider::ProviderKind;

use crate::services::message_outbox::source_registry::{SendCallerClass, validate_send_source_for};

#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_message_with_backends_and_delivery_id_for_caller(
    registry: &(impl RuntimeHealth + ChannelRuntimeHttp),
    pg_pool: Option<&PgPool>,
    target: &str,
    content: &str,
    source: &str,
    bot: &str,
    summary: Option<&str>,
    delivery_id: Option<ManualOutboundDeliveryId<'_>>,
    options: ManualOutboundOptions,
    caller_class: SendCallerClass,
) -> (&'static str, String) {
    send_message_with_backends_and_delivery_options_for_caller(
        registry,
        pg_pool,
        target,
        content,
        source,
        bot,
        summary,
        delivery_id,
        options,
        caller_class,
    )
    .await
}

const HEADLESS_TURN_OUTBOX_SOURCE: &str = "headless_turn";

pub(super) fn production_manual_outbound_client(
    http: std::sync::Arc<serenity::Http>,
) -> SerenityManualOutboundClient {
    SerenityManualOutboundClient { http }
}

pub fn dm_default_agent_authorizes_unmapped_private_channel(
    is_private_channel: bool,
    source: &str,
    provider: &ProviderKind,
    session_bound_to_provider: bool,
) -> bool {
    if !is_private_channel {
        return false;
    }

    let source = source.trim();
    crate::services::discord::agentdesk_config::dm_default_agent_allows_outbound_source(
        provider, source,
    ) || (source == HEADLESS_TURN_OUTBOX_SOURCE
        && session_bound_to_provider
        && crate::services::discord::agentdesk_config::resolve_dm_default_agent(provider).is_some())
}

#[derive(Clone, Debug, Default)]
pub struct ManualOutboundOptions {
    /// Set by agent announce entry points after establishing caller identity.
    pub announce_audit_actor: Option<crate::services::discord::announce_audit::AnnounceActor>,
    pub body_census: Option<serde_json::Value>,
    pub output_origin:
        Option<crate::services::cluster::intake_router_hook::owner_record::output::Artifact>,
    pub allow_unbound_internal_channel: bool,
    /// Grants the durable message-outbox producer access to its reserved
    /// delivery-id namespace and inline Discord nonce rollout. This is
    /// intentionally independent from unbound-channel authorization.
    pub trusted_internal_outbox: bool,
    pub channel_owner_provider: Option<ProviderKind>,
    pub image_attachment:
        Option<std::sync::Arc<crate::services::message_outbox::StoredOutboxAttachment>>,
    pub record_transcript: bool,
    pub transcript_source_label: Option<String>,
}

/// Provider-owned notices use the same channel runtime credentials as tool cards.
pub async fn resolve_manual_bot_http(
    registry: &(impl RuntimeHealth + ChannelRuntimeHttp),
    bot: &str,
    channel_id: ChannelId,
    options: &ManualOutboundOptions,
) -> Result<std::sync::Arc<serenity::Http>, (&'static str, String)> {
    if let Some(provider) = options.channel_owner_provider.as_ref() {
        return crate::services::discord::session_notice::provider_http(
            registry, provider, channel_id,
        )
        .await
        .map_err(|error| ("503 Service Unavailable", error));
    }
    resolve_bot_http(bot, |role| registry.utility_bot_http_clone(role), async {
        registry.provider_bot_http(bot).await
    })
    .await
}

/// The durable routing cursor owns retries; this only resolves the bot and posts once.
pub async fn post_routing_notice(
    registry: &(impl RuntimeHealth + ChannelRuntimeHttp),
    channel_id: u64,
    content: &str,
    bot: &str,
    nonce: &str,
) -> Result<String, (&'static str, String)> {
    let channel = ChannelId::new(channel_id);
    let http = resolve_manual_bot_http(registry, bot, channel, &Default::default()).await?;
    super::manual_delivery::post_with_stored_nonce(
        &production_manual_outbound_client(http),
        channel,
        content,
        nonce,
    )
    .await
    .map_err(|error| ("500 Internal Server Error", error))
}

pub struct RemoteMailboxPort {
    http: std::sync::Arc<serenity::Http>,
    channel: ChannelId,
}

pub async fn remote_mailbox_port(
    registry: &impl RuntimeHealth,
    (channel, guild, bot): (u64, u64, u64),
) -> Result<RemoteMailboxPort, &'static str> {
    let channel = std::num::NonZeroU64::new(channel)
        .map(|id| ChannelId::new(id.get()))
        .ok_or("409 Conflict")?;
    if guild == 0 || bot == 0 {
        return Err("409 Conflict");
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        for (_, shared) in registry.unbound_runtime_snapshot().await.entries {
            let Some(http) = shared.serenity_http_or_token_fallback() else {
                continue;
            };
            let cached = shared.http.cached_serenity_ctx.get();
            let matches = if let Some(ctx) = cached {
                ctx.cache.current_user().id.get() == bot
            } else {
                http.get_current_user()
                    .await
                    .is_ok_and(|user| user.id.get() == bot)
            };
            if !matches {
                continue;
            }
            match channel.to_channel(&http).await {
                Ok(serenity::Channel::Guild(verified))
                    if verified.id == channel
                        && verified.guild_id.get() == guild
                        && verified.kind == serenity::ChannelType::Text =>
                {
                    return Ok(RemoteMailboxPort { http, channel });
                }
                Ok(_) => return Err("409 Conflict"),
                Err(error) => return Err(remote_mailbox_status(&error)),
            }
        }
        Err("503 Service Unavailable")
    })
    .await
    .map_err(|_| "503 Service Unavailable")?
}

fn remote_mailbox_status(error: &serenity::Error) -> &'static str {
    if matches!(error, serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response))
        if matches!(response.status_code.as_u16(), 400 | 401 | 403 | 404 | 413 | 422))
    {
        "409 Conflict"
    } else {
        "503 Service Unavailable"
    }
}

impl RemoteMailboxPort {
    pub async fn post(&self, content: &str, nonce: &str) -> Result<u64, &'static str> {
        let content =
            super::super::http::discord_content_or_zwsp(content).map_err(|_| "409 Conflict")?;
        let message = serenity::CreateMessage::new()
            .content(content)
            .allowed_mentions(serenity::CreateAllowedMentions::new().replied_user(false))
            .flags(serenity::MessageFlags::SUPPRESS_EMBEDS)
            .nonce(serenity::model::channel::Nonce::String(nonce.to_string()))
            .enforce_nonce(true);
        let send = super::raw_output::request(
            self.channel,
            super::raw_output::Operation::Post,
            self.channel.send_message(&self.http, message),
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), send)
            .await
            .map_err(|_| "503 Service Unavailable")?
            .map(|message| message.id.get())
            .map_err(|error| remote_mailbox_status(&error))
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn send_message_with_backends_and_delivery_options(
    registry: &(impl RuntimeHealth + ChannelRuntimeHttp),
    pg_pool: Option<&PgPool>,
    target: &str,
    content: &str,
    source: &str,
    bot: &str,
    summary: Option<&str>,
    delivery_id: Option<ManualOutboundDeliveryId<'_>>,
    options: ManualOutboundOptions,
) -> (&'static str, String) {
    send_message_with_backends_and_delivery_options_for_caller(
        registry,
        pg_pool,
        target,
        content,
        source,
        bot,
        summary,
        delivery_id,
        options,
        SendCallerClass::LoopbackInternal,
    )
    .await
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

#[allow(clippy::too_many_arguments)]
async fn send_message_with_backends_and_delivery_options_for_caller(
    registry: &(impl RuntimeHealth + ChannelRuntimeHttp),
    pg_pool: Option<&PgPool>,
    target: &str,
    content: &str,
    source: &str,
    bot: &str,
    summary: Option<&str>,
    delivery_id: Option<ManualOutboundDeliveryId<'_>>,
    options: ManualOutboundOptions,
    caller_class: SendCallerClass,
) -> (&'static str, String) {
    if rejects_untrusted_message_outbox_delivery_id(delivery_id, options.trusted_internal_outbox) {
        return (
            "400 Bad Request",
            serde_json::json!({
                "ok": false,
                "error": "delivery_id correlation namespace is reserved"
            })
            .to_string(),
        );
    }
    if options.image_attachment.is_some() && !options.trusted_internal_outbox {
        return (
            "400 Bad Request",
            r#"{"ok":false,"error":"binary attachment requires trusted outbox"}"#.to_string(),
        );
    }
    if content.is_empty() {
        return (
            "400 Bad Request",
            r#"{"ok":false,"error":"content is required"}"#.to_string(),
        );
    }

    let channel_id_raw = match resolve_send_target_channel_id_with_backends(pg_pool, target).await {
        Ok(id) => id,
        Err(SendTargetResolutionError::BadRequest(message)) => {
            return (
                "400 Bad Request",
                serde_json::json!({"ok": false, "error": message}).to_string(),
            );
        }
        Err(SendTargetResolutionError::NotFound(message)) => {
            return (
                "404 Not Found",
                serde_json::json!({"ok": false, "error": message}).to_string(),
            );
        }
        Err(SendTargetResolutionError::Internal(message)) => {
            return (
                "500 Internal Server Error",
                serde_json::json!({"ok": false, "error": message}).to_string(),
            );
        }
    };

    let channel_id = ChannelId::new(channel_id_raw);

    // Validate source is a known agent role_id or internal system source.
    // Issue #2047 Finding 9 — don't echo the caller-supplied label back in the
    // response body. That made enumerating the whitelist trivial and gave a
    // log-injection assist. The full label is preserved in `tracing::warn!`
    // for operators.
    let source_allowed = if caller_class == SendCallerClass::LoopbackInternal {
        is_allowed_send_source(source)
    } else {
        is_allowed_send_source_for(source, caller_class)
    };
    if !source_allowed {
        tracing::warn!(
            source,
            bot,
            caller_class = ?caller_class,
            "/api/discord/send rejected: source label not allowed for caller class"
        );
        return (
            "403 Forbidden",
            r#"{"ok":false,"error":"source not allowed for this caller"}"#.to_string(),
        );
    }

    // Verify target channel exists in role-map (authorization check).
    // If the target is a thread, resolve its parent channel and check that instead.
    // Pass channel name so byChannelName-style configs can match.
    if crate::services::discord::settings::resolve_role_binding(channel_id, None).is_none() {
        let routine_parent_hint = routine_thread_parent_hint(pg_pool, channel_id).await;
        let mut authorized = false;
        let mut target_channel_accessible = false;
        let mut discord_parent = None;
        // Try resolving as a thread: fetch channel info and check parent_id.
        //
        // Issue #2047 Finding 10 — also use the fetched channel name to retry
        // the byChannelName fallback for the target channel itself. The first
        // `resolve_role_binding(channel_id, None)` above can only match
        // `byChannelId` entries; a channel registered with `byChannelName`
        // only was previously blocked even though it is legitimately mapped.
        let http = resolve_manual_bot_http(registry, bot, channel_id, &options)
            .await
            .ok();
        if let Some(http) = http.as_deref() {
            if let Ok(channel) = channel_id.to_channel(http).await {
                target_channel_accessible = true;
                let is_private_channel = matches!(&channel, serenity::Channel::Private(_));
                if !authorized
                    && registry
                        .dm_default_agent_authorizes_private_channel(
                            channel_id,
                            is_private_channel,
                            source,
                        )
                        .await
                {
                    authorized = true;
                    tracing::info!(
                        target_channel_id = channel_id.get(),
                        source,
                        bot,
                        "allowing outbound delivery to dm_default_agent-bound private channel"
                    );
                }
                // `Channel::guild` consumes the value, so derive the target
                // channel name first via `clone()`; the original `channel`
                // is then consumed by the thread/parent walk below.
                let target_name = channel.clone().guild().map(|gc| gc.name.clone());
                // First: byChannelName retry on the *target* channel itself.
                if !authorized
                    && crate::services::discord::settings::resolve_role_binding(
                        channel_id,
                        target_name.as_deref(),
                    )
                    .is_some()
                {
                    authorized = true;
                }
                if let Some(guild_channel) = channel.guild() {
                    if let Some(parent_id) = guild_channel.parent_id {
                        discord_parent = Some(parent_id);
                        if let Some(expected_parent) = routine_parent_hint {
                            if expected_parent != parent_id {
                                tracing::warn!(
                                    target_channel_id = channel_id.get(),
                                    actual_parent_id = parent_id.get(),
                                    expected_parent_id = expected_parent.get(),
                                    "routine thread parent hint did not match Discord parent"
                                );
                            }
                        }
                        // Resolve parent channel name for byChannelName configs
                        let parent_name = if let Ok(parent_ch) = parent_id.to_channel(http).await {
                            parent_ch.guild().map(|pg| pg.name.clone())
                        } else {
                            None
                        };
                        if crate::services::discord::settings::resolve_role_binding(
                            parent_id,
                            parent_name.as_deref(),
                        )
                        .is_some()
                        {
                            authorized = true;
                        }
                    }
                }
            }
        }
        let hint_name = match (discord_parent, routine_parent_hint, http.as_deref()) {
            (None, Some(parent), Some(http)) if !authorized => parent
                .to_channel(http)
                .await
                .ok()
                .and_then(|parent| parent.guild())
                .map(|parent| parent.name),
            _ => None,
        };
        if !authorized
            && routine_hint_authorizes(discord_parent, routine_parent_hint, hint_name.as_deref())
        {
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
            return (
                "403 Forbidden",
                r#"{"ok":false,"error":"channel not in role-map"}"#.to_string(),
            );
        }
    }

    // Utility bot aliases resolve through UtilityBotRole before provider lookup.
    let http = match resolve_manual_bot_http(registry, bot, channel_id, &options).await {
        Ok(h) => h,
        Err(resp) => return resp,
    };

    let outbound_client = production_manual_outbound_client(http);
    send_authorized_manual_message(
        &outbound_client,
        shared_outbound_deduper(),
        ResolvedManualMessage {
            channel_id_raw,
            target,
            pg_pool,
            record_transcript: options.record_transcript,
            transcript_source_label: options.transcript_source_label.as_deref(),
            notification: ManualNotification {
                channel_id: &channel_id_raw.to_string(),
                content,
                bot,
                source,
                summary,
                delivery_id,
                headless_nonce_enabled: false,
                attachment: None,
            },
        },
        &options,
    )
    .await
}

/// Backward-compatible label gate. New code paths should call
/// [`is_allowed_send_source_for`] with an explicit caller-class. This wrapper
/// behaves as if the call came from `LoopbackInternal` so existing in-process
/// publishers (lifecycle notifier, headless turn, …) keep working without
/// surface-level rewrites.
fn is_allowed_send_source(source: &str) -> bool {
    is_allowed_send_source_for(source, SendCallerClass::LoopbackInternal)
}

/// Issue #2047 Finding 7 — gate the `source` label by caller-class.
pub fn is_allowed_send_source_for(source: &str, caller: SendCallerClass) -> bool {
    validate_send_source_for(source, caller).is_ok()
}

/// A routine thread whose Discord parent could not be read falls back to its owner's bound channel.
fn routine_hint_authorizes(
    discord_parent: Option<ChannelId>,
    routine_parent_hint: Option<ChannelId>,
    hint_name: Option<&str>,
) -> bool {
    discord_parent.is_none()
        && routine_parent_hint.is_some_and(|parent| {
            crate::services::discord::settings::resolve_role_binding(parent, hint_name).is_some()
        })
}

#[cfg(test)]
mod send_source_tests {
    use super::{
        dm_default_agent_authorizes_unmapped_private_channel, is_allowed_send_source_for,
        rejects_untrusted_message_outbox_delivery_id, routine_hint_authorizes,
    };
    use crate::services::message_outbox::source_registry::SendCallerClass;
    use crate::services::provider::ProviderKind;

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
        // Unbound-channel permission is not message-outbox authority.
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
        // Issue #2047 Finding 7 — dashboards / browser callers must not be
        // able to claim 강력 internal labels.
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

    fn dashboard_can_use_dashboard_or_known_agent_role_labels() {
        assert!(is_allowed_send_source_for(
            "dashboard",
            SendCallerClass::Dashboard
        ));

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
    provider: codex
    channels:
      codex:
        id: "123"
        prompt_file: "/tmp/project-agentdesk.md"
        workspace: "/tmp"
        provider: codex
"#,
        )
        .unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );
        checkpoint(&[("AGENTDESK_ROOT_DIR", temp.path().as_os_str())]);

        assert!(is_allowed_send_source_for(
            "project-agentdesk",
            SendCallerClass::Dashboard
        ));
    }

    use crate::config::test_env::panic_probe::{assert_root_restored, checkpoint};

    #[test]
    fn dashboard_role_labels_restores_env_after_panic_present() {
        assert_root_restored(true, dashboard_can_use_dashboard_or_known_agent_role_labels);
    }

    #[test]
    fn unknown_caller_class_only_allows_known_agents() {
        // Without a verified caller class we still let messages through when
        // the source matches a registered agent role id (the agent identity
        // itself is the attestation). Strong internal labels are denied.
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
    fn dm_default_agent_allows_headless_private_channel_when_provider_bound() {
        let _lock = crate::config::shared_test_env_lock()
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp = tempfile::tempdir().unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        std::fs::create_dir_all(temp.path().join("config")).unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        std::fs::write(
            temp.path().join("config/agentdesk.yaml"),
            r#"
server: {}
discord:
  dm_default_agent: family-counsel
agents:
  - id: family-counsel
    name: Family Counsel
    provider: claude
    channels:
      claude:
        id: "123"
        prompt_file: "/tmp/family-counsel.md"
        workspace: "/tmp"
        provider: claude
"#,
        )
        .unwrap(); // agentdesk-audit: allow-unwrap — test setup in #[cfg(test)] mod
        let _root_env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            temp.path(),
        );

        assert!(dm_default_agent_authorizes_unmapped_private_channel(
            true,
            "headless_turn",
            &ProviderKind::Claude,
            true,
        ));
        assert!(!dm_default_agent_authorizes_unmapped_private_channel(
            true,
            "headless_turn",
            &ProviderKind::Claude,
            false,
        ));
        assert!(!dm_default_agent_authorizes_unmapped_private_channel(
            false,
            "headless_turn",
            &ProviderKind::Claude,
            true,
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
        provider: claude
      codex: "routine-parent"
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
pub use wire_support::deliver_options_on_wire;

/// Manual sends against a fake Discord REST endpoint, for tests here and above this crate.
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord::outbound) mod wire_support {
    use super::*;
    use crate::services::discord::outbound::OutboundDeduper;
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

    pub(in crate::services::discord::outbound) type WirePayload = (Value, Vec<u8>);
    pub(in crate::services::discord::outbound) const CHANNEL_ID: u64 = 7001;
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

    pub(in crate::services::discord::outbound) fn discord_message_json(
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
    pub(in crate::services::discord::outbound) struct Wire {
        pub(in crate::services::discord::outbound) payloads: Arc<Mutex<Vec<WirePayload>>>,
        pub(in crate::services::discord::outbound) messages: Arc<Mutex<BTreeMap<String, u64>>>,
        pub(in crate::services::discord::outbound) lose_next_receipt:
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
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"code":50013,"message":"receipt lost after acceptance"})),
            )
                .into_response();
        }
        (StatusCode::OK, Json(discord_message_json(id, &content))).into_response()
    }

    pub(in crate::services::discord::outbound) async fn client() -> (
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
        (state, SerenityManualOutboundClient { http }, task)
    }

    pub async fn deliver_options_on_wire(
        options: super::ManualOutboundOptions,
        content: &str,
        correlation: &str,
        semantic: &str,
    ) -> (&'static str, String, Vec<(Value, Vec<u8>)>) {
        let (wire, client, task) = client().await;
        let (status, body) = send_authorized_manual_message(
            &client,
            &OutboundDeduper::new(),
            ResolvedManualMessage {
                channel_id_raw: 7001,
                target: "channel:7001",
                pg_pool: None,
                record_transcript: false,
                transcript_source_label: None,
                notification: ManualNotification {
                    channel_id: "7001",
                    content,
                    bot: "notify",
                    source: "scheduled_message",
                    summary: None,
                    delivery_id: Some(ManualOutboundDeliveryId {
                        correlation_id: correlation,
                        semantic_event_id: semantic,
                    }),
                    headless_nonce_enabled: false,
                    attachment: None,
                },
            },
            &options,
        )
        .await;
        let payloads = wire.payloads.lock().unwrap().clone();
        task.abort();
        (status, body, payloads)
    }
}
