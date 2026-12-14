//! Delivery policy for actionable operational outbox alerts (#4449).
//!
//! The durable row keeps its existing channel target and dedupe identity.  An
//! announce-bot post is the primary delivery so the configured operations
//! channel receives the notice through its resident role. Non-turn provenance
//! keeps the notice out of intervention intake. If that bot cannot deliver,
//! retry once with the notify bot so the human-visible alert survives an
//! announce credential/runtime failure. Informational rows never enter this
//! fallback path.

use sqlx::{PgPool, Row};

use super::PendingMessageOutboxRow;
use crate::domain::outbound::outbox::source::RETIRED_SEND_SOURCES;
use crate::services::discord::health::HealthRegistry;

#[path = "outbox_actionable_delivery/routine_incident.rs"]
pub(super) mod routine_incident;
#[cfg(test)]
#[path = "outbox_actionable_delivery/routine_incident_pg_tests.rs"]
mod routine_incident_pg_tests;
#[path = "outbox_actionable_delivery/routing_notice.rs"]
mod routing_notice;
#[path = "outbox_actionable_delivery/session_notice.rs"]
mod session_notice;

fn should_fallback_to_notify(
    status: &str,
    primary_bot: &str,
    source: &str,
    reason_code: Option<&str>,
) -> bool {
    status != "200 OK"
        && primary_bot == crate::services::message_outbox::ACTIONABLE_OPS_ALERT_BOT
        && crate::services::message_outbox::is_actionable_ops_alert(source, reason_code)
}

fn delivery_content(content: &str, source: &str, reason_code: Option<&str>) -> String {
    if crate::services::message_outbox::is_non_turn_operational_alert(source, reason_code) {
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(content)
    } else {
        content.to_string()
    }
}

pub(super) fn delivery_options(
    row: &PendingMessageOutboxRow,
) -> Result<crate::services::discord::health::ManualOutboundOptions, &'static str> {
    let attachment = row.attachment.clone()?;
    Ok(crate::services::discord::health::ManualOutboundOptions {
        allow_unbound_internal_channel: true,
        trusted_internal_outbox: true,
        channel_owner_provider: if row.source
            == crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE
            && row.reason_code.as_deref() == Some("lifecycle.background_task_complete")
        {
            Some(
                crate::services::provider::ProviderKind::from_str(&row.bot)
                    .ok_or("background completion requires its provider bot")?,
            )
        } else {
            None
        },
        image_attachment: attachment,
        ..Default::default()
    })
}

async fn deliver_with_bot(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
    bot: &str,
) -> (&'static str, String) {
    let mut options = match delivery_options(row) {
        Ok(options) => options,
        Err(error) => return ("400 Bad Request", error.to_string()),
    };
    if row.source == "headless_turn" {
        let stored = sqlx::query(
            "SELECT output_origin, to_jsonb(m)->'body_census' AS body_census
             FROM message_outbox m WHERE id=$1 AND target=$2 AND content=$3",
        )
        .bind(row.id)
        .bind(&row.target)
        .bind(&row.content)
        .fetch_one(pg_pool)
        .await;
        let stored = match stored {
            Ok(row) => row,
            Err(_) => {
                // Observation projection failure must not replace the original authority lookup.
                match sqlx::query("SELECT output_origin FROM message_outbox WHERE id=$1 AND target=$2 AND content=$3")
                    .bind(row.id).bind(&row.target).bind(&row.content).fetch_one(pg_pool).await {
                    Ok(row) => row,
                    Err(error) => return ("503 Service Unavailable", error.to_string()),
                }
            }
        };
        options.body_census = stored.try_get("body_census").ok().flatten();
        let stored = stored.try_get::<Option<serde_json::Value>, _>("output_origin");
        options.output_origin = match stored {
            Ok(Some(stamp)) => match serde_json::from_value(stamp) {
                Ok(origin) => Some(origin),
                Err(error) => return ("409 Conflict", error.to_string()),
            },
            Ok(None) => None,
            Err(error) => return ("503 Service Unavailable", error.to_string()),
        };
    } else {
        options.body_census = sqlx::query_scalar::<_, Option<serde_json::Value>>(
            "SELECT to_jsonb(m)->'body_census' FROM message_outbox m WHERE id=$1 AND target=$2 AND content=$3",
        )
        .bind(row.id)
        .bind(&row.target)
        .bind(&row.content)
        .fetch_one(pg_pool)
        .await
        .ok()
        .flatten();
    }
    let (correlation_id, semantic_event_id) = row.delivery_ids();
    let content = delivery_content(&row.content, &row.source, row.reason_code.as_deref());
    crate::services::discord::health::send_message_with_backends_and_delivery_options(
        registry,
        Some(pg_pool),
        &row.target,
        &content,
        &row.source,
        bot,
        None,
        Some(crate::domain::outbound::key::ManualOutboundDeliveryId {
            correlation_id: &correlation_id,
            semantic_event_id: &semantic_event_id,
        }),
        options,
    )
    .await
}

async fn deliver_delegation_accept(
    registry: &HealthRegistry,
    pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> (String, String) {
    use crate::services::discord::{delegation_card, http, session_notice};
    use poise::serenity_prelude as serenity;

    if row.attachment.as_ref().is_ok_and(Option::is_some) {
        return (
            "400 Bad Request".into(),
            "delegation card cannot carry an attachment".into(),
        );
    }
    let (provider, channel, buttons) = match delegation_card::prepare_accept_card(
        pool,
        (
            row.target.as_str(),
            row.bot.as_str(),
            row.session_key.as_deref(),
            row.content.as_str(),
        ),
    )
    .await
    {
        Ok(prepared) => prepared,
        Err((status, body)) if status.starts_with('5') => {
            return (routine_incident::DEFINITELY_NOT_SENT.into(), body);
        }
        Err(error) => return error,
    };
    let http = match session_notice::provider_http(registry, &provider, channel).await {
        Ok(http) => http,
        Err(error) => return (routine_incident::DEFINITELY_NOT_SENT.into(), error),
    };
    match http::send_channel_message_with_components(&http, channel, &row.content, buttons).await {
        Ok(message) => (
            "200 OK".into(),
            serde_json::json!({"ok": true, "message_id": message.id.get().to_string()}).to_string(),
        ),
        Err(error) => {
            let code = match &error {
                serenity::Error::Http(serenity::http::HttpError::UnsuccessfulRequest(response)) => {
                    Some(response.status_code.as_u16())
                }
                _ => None,
            };
            let status = match code {
                Some(400) => "400 Bad Request",
                Some(401 | 403) => "403 Forbidden",
                Some(404) => "404 Not Found",
                Some(429) => routine_incident::DEFINITELY_NOT_SENT,
                _ => "503 Service Unavailable",
            };
            (
                status.into(),
                crate::utils::redact::redact_known_secrets(&error.to_string()),
            )
        }
    }
}

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> (String, String) {
    if RETIRED_SEND_SOURCES.contains(&row.source.as_str()) {
        return ("retired_source".into(), "retired_source".into());
    }
    if row.source == crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE
        && row.reason_code.as_deref()
            == Some(crate::services::message_outbox::routine_incident::DELEGATION_ACCEPT)
    {
        return deliver_delegation_accept(registry, pg_pool, row).await;
    }
    if let Some(result) = crate::services::discord::outbound::recovery_notice::deliver(
        registry,
        (&row.source, row.reason_code.as_deref()),
        (&row.target, &row.bot),
        (&row.content, row.session_key.as_deref()),
    )
    .await
    {
        return result;
    }
    let routing =
        row.source == crate::services::cluster::intake_router_hook::owner_record::event::SOURCE;
    if routing {
        return routing_notice::deliver(registry, pg_pool, row).await;
    }
    if let Some(result) = session_notice::deliver(registry, pg_pool, row).await {
        return result;
    }
    let thread_owner = match routine_thread_owner(registry, pg_pool, row).await {
        Ok(owner) => owner,
        Err(unread) => return unread,
    };
    let primary_bot = match thread_owner {
        Some(owner) => std::borrow::Cow::Owned(owner),
        None => crate::services::message_outbox::delivery_bot_for_target_session(
            &row.target,
            &row.bot,
            row.session_key.as_deref(),
        ),
    };
    let (status, error) = deliver_with_bot(registry, pg_pool, row, primary_bot.as_ref()).await;
    if row.source == "headless_turn" && status == "409 Conflict" {
        if let Err(error) = sqlx::query("UPDATE message_outbox SET status='held',error=$2,claim_owner=NULL,claimed_at=NULL WHERE id=$1 AND status='processing' AND claim_owner=$3 AND claimed_at=$4")
            .bind(row.id).bind(format!("output origin withheld: {error}")).bind(&row.claim_owner).bind(row.claimed_at)
            .execute(pg_pool).await {
            return ("503 Service Unavailable".into(), error.to_string());
        }
    }
    if !should_fallback_to_notify(
        status,
        primary_bot.as_ref(),
        &row.source,
        row.reason_code.as_deref(),
    ) {
        return (status.to_string(), error);
    }

    tracing::warn!(
        outbox_id = row.id,
        source = row.source,
        reason_code = row.reason_code.as_deref(),
        primary_status = status,
        primary_error = %error,
        "actionable ops alert announce delivery failed; falling back to notify bot"
    );
    let (fallback_status, fallback_error) = deliver_with_bot(
        registry,
        pg_pool,
        row,
        crate::domain::bot_role::UtilityBotRole::Notify.alias(),
    )
    .await;
    (fallback_status.to_string(), fallback_error)
}

async fn routine_thread_owner(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> Result<Option<String>, (String, String)> {
    if row.source != "routine-runtime"
        || row.bot == crate::services::message_outbox::ACTIONABLE_OPS_ALERT_BOT
    {
        return Ok(None);
    }
    let Some(thread) = row
        .target
        .strip_prefix("channel:")
        .and_then(|id| id.parse::<u64>().ok())
    else {
        return Ok(None);
    };
    match crate::services::routines::discord_log::routine_thread_delivery_bot(
        pg_pool, registry, thread,
    )
    .await
    {
        None => Ok(None),
        Some(Ok(owner)) => Ok(Some(owner)),
        Some(Err(unread)) if unread.transient => {
            Err(("503 Service Unavailable".into(), unread.message))
        }
        Some(Err(unread)) => Err(("422 Unprocessable Entity".into(), unread.message)),
    }
}

pub(super) fn failure_action(
    row: &PendingMessageOutboxRow,
    status: &str,
) -> super::MessageOutboxFailureAction {
    if status.starts_with("403 ")
        || status.starts_with("422 ")
        || row.attachment.is_err()
        || (row.attachment.as_ref().is_ok_and(Option::is_some) && status == "400 Bad Request")
        || RETIRED_SEND_SOURCES.contains(&row.source.as_str())
        || (row.source == crate::services::cluster::intake_router_hook::owner_record::event::SOURCE
            && status == routing_notice::UNRESOLVED)
    {
        super::MessageOutboxFailureAction::Fail {
            retry_count: row.retry_count,
        }
    } else {
        let action = super::message_outbox_failure_action(row.retry_count);
        match action {
            // A failed routing POST must resume while its stored nonce still deduplicates.
            super::MessageOutboxFailureAction::Retry { retry_count, .. }
                if row.source
                        == crate::services::cluster::intake_router_hook::owner_record::event::SOURCE =>
            {
                super::MessageOutboxFailureAction::Retry {
                    retry_count,
                    backoff_secs: crate::services::cluster::intake_router_hook::owner_record::event::RETRY_SECONDS,
                }
            }
            action => action,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{delivery_content, should_fallback_to_notify};

    #[test]
    fn background_notice_selects_provider_owner_and_defers_without_notify_fallback() {
        let mut row = super::PendingMessageOutboxRow {
            id: 1,
            target: "channel:42".into(),
            content: "-# ✅ done".into(),
            bot: "claude".into(),
            source: "lifecycle_notifier".into(),
            reason_code: Some("lifecycle.background_task_complete".into()),
            session_key: Some("footer_background:ch:42:event".into()),
            retry_count: 0,
            attachment: Ok(None),
            claim_owner: "fixture".into(),
            claimed_at: chrono::Utc::now(),
        };
        let options = super::delivery_options(&row).unwrap();
        assert_eq!(
            options.channel_owner_provider,
            Some(crate::services::provider::ProviderKind::Claude)
        );
        assert!(options.trusted_internal_outbox);
        assert_eq!(
            super::delivery_content(&row.content, &row.source, row.reason_code.as_deref()),
            row.content
        );
        assert!(!should_fallback_to_notify(
            "503 Service Unavailable",
            "claude",
            &row.source,
            row.reason_code.as_deref()
        ));
        assert!(matches!(
            super::failure_action(&row, "503 Service Unavailable"),
            super::super::MessageOutboxFailureAction::Retry { .. }
        ));
        assert!(matches!(
            super::failure_action(&row, "403 Forbidden"),
            super::super::MessageOutboxFailureAction::Fail { retry_count: 0 }
        ));
        assert!(matches!(
            super::failure_action(&row, "422 Unprocessable Entity"),
            super::super::MessageOutboxFailureAction::Fail { retry_count: 0 }
        ));
        row.bot = "notify".into();
        assert!(super::delivery_options(&row).is_err());
        row.reason_code = Some("runtime_started".into());
        assert!(
            super::delivery_options(&row)
                .unwrap()
                .channel_owner_provider
                .is_none()
        );
    }

    #[test]
    fn notify_fallback_requires_a_failed_actionable_announce_delivery() {
        assert!(should_fallback_to_notify(
            "500 Internal Server Error",
            "announce",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        ));
        assert!(!should_fallback_to_notify(
            "200 OK",
            "announce",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        ));
        assert!(!should_fallback_to_notify(
            "500 Internal Server Error",
            "notify",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        ));
        assert!(!should_fallback_to_notify(
            "500 Internal Server Error",
            "announce",
            "auto-queue-monitor",
            Some("auto_queue.monitor_recovery"),
        ));
    }

    #[test]
    fn operational_alert_delivery_adds_non_turn_provenance() {
        let routine = delivery_content(
            "루틴 실패 · 실행 이력 /routines",
            "routine-runtime",
            Some("routine_run_attention"),
        );
        assert!(crate::services::discord::dispatch_policy::has_non_turn_provenance(&routine));
        let marked = delivery_content(
            "watchdog alert",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        );
        assert!(crate::services::discord::dispatch_policy::has_non_turn_provenance(&marked));
        assert_eq!(
            delivery_content("handoff", "lifecycle_notifier", Some("runtime_started")),
            "handoff"
        );
    }
}
