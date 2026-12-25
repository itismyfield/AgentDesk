//! Delivery policy for actionable operational outbox alerts (#4449).
//!
//! The durable row keeps its existing channel target and dedupe identity.  An
//! announce-bot post is the primary delivery so the configured operations
//! channel receives the notice through its resident role. Non-turn provenance
//! keeps the notice out of intervention intake. If that bot cannot deliver,
//! retry once with the notify bot so the human-visible alert survives an
//! announce credential/runtime failure. Informational rows never enter this
//! fallback path.

use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::domain::outbound::outbox::source::RETIRED_SEND_SOURCES;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::outbound::send_gate::{
    ManualDeliveryAttempt, attempt_manual_delivery,
};

#[path = "outbox_actionable_delivery/routine_incident.rs"]
pub(super) mod routine_incident;
#[cfg(test)]
#[path = "outbox_actionable_delivery/routine_incident_pg_tests.rs"]
mod routine_incident_pg_tests;
#[path = "outbox_actionable_delivery/routing_notice.rs"]
mod routing_notice;
#[path = "outbox_actionable_delivery/session_notice.rs"]
mod session_notice;

pub(super) enum DeliveryAttempt {
    BeforePost(String, String),
    Attempted(String, String),
}

impl From<(String, String)> for DeliveryAttempt {
    fn from((status, body): (String, String)) -> Self {
        Self::Attempted(status, body)
    }
}

impl From<ManualDeliveryAttempt> for DeliveryAttempt {
    fn from(attempt: ManualDeliveryAttempt) -> Self {
        match attempt {
            Ok((status, body)) => Self::Attempted(status.into(), body),
            Err((status, body)) => Self::BeforePost(status.into(), body),
        }
    }
}

impl DeliveryAttempt {
    pub(super) fn response(&self) -> (&str, &str) {
        match self {
            Self::BeforePost(status, body) | Self::Attempted(status, body) => (status, body),
        }
    }

    pub(super) fn into_response(self) -> (String, String) {
        match self {
            Self::BeforePost(status, body) | Self::Attempted(status, body) => (status, body),
        }
    }
}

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
) -> ManualDeliveryAttempt {
    let mut options = match delivery_options(row) {
        Ok(options) => options,
        Err(error) => return Err(("400 Bad Request", error.to_string())),
    };
    if row.source == "headless_turn" {
        let stored = sqlx::query_scalar::<_, Option<serde_json::Value>>(
            "SELECT output_origin FROM message_outbox WHERE id=$1 AND target=$2 AND content=$3",
        )
        .bind(row.id)
        .bind(&row.target)
        .bind(&row.content)
        .fetch_one(pg_pool)
        .await;
        options.output_origin = match stored {
            Ok(Some(stamp)) => match serde_json::from_value(stamp) {
                Ok(origin) => Some(origin),
                Err(error) => return Err(("409 Conflict", error.to_string())),
            },
            Ok(None) => None,
            Err(error) => return Err(("503 Service Unavailable", error.to_string())),
        };
    }
    let (correlation_id, semantic_event_id) = row.delivery_ids();
    let content = delivery_content(&row.content, &row.source, row.reason_code.as_deref());
    attempt_manual_delivery(
        registry,
        Some(pg_pool),
        (&row.target, &content, &row.source, bot),
        (
            None,
            Some(crate::domain::outbound::key::ManualOutboundDeliveryId {
                correlation_id: &correlation_id,
                semantic_event_id: &semantic_event_id,
            }),
        ),
        options,
    )
    .await
}

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> DeliveryAttempt {
    if row
        .reason_code
        .as_deref()
        .is_some_and(|reason| reason.starts_with("remote_agent."))
    {
        match adk_runtime::services::remote_agent_mailbox::destination(
            pg_pool,
            row.id,
            &row.content,
        )
        .await
        {
            Ok(Some(owner)) => {
                return routing_notice::deliver_owned(registry, pg_pool, row, owner)
                    .await
                    .into();
            }
            Ok(None) => (),
            Err(error) => {
                return DeliveryAttempt::BeforePost(
                    "503 Service Unavailable".into(),
                    error.to_string(),
                );
            }
        }
    }
    if RETIRED_SEND_SOURCES.contains(&row.source.as_str()) {
        return DeliveryAttempt::BeforePost("retired_source".into(), "retired_source".into());
    }
    if row.source == crate::services::message_outbox::routine_incident::DECISION_FOLLOWUP {
        let send = crate::services::discord::decisions::followup::send;
        return send(registry, pg_pool, row.id, &row.content).await.into();
    }
    if let Some(result) = crate::services::discord::outbound::recovery_notice::deliver(
        registry,
        (&row.source, row.reason_code.as_deref()),
        (&row.target, &row.bot),
        (&row.content, row.session_key.as_deref()),
    )
    .await
    {
        return result.into();
    }
    let routing =
        row.source == crate::services::cluster::intake_router_hook::owner_record::event::SOURCE;
    if routing {
        return routing_notice::deliver(registry, pg_pool, row).await.into();
    }
    if let Some(result) = session_notice::deliver(registry, pg_pool, row).await {
        return result.into();
    }
    let thread_owner = match routine_thread_owner(registry, pg_pool, row).await {
        Ok(owner) => owner,
        Err((status, body)) => return DeliveryAttempt::BeforePost(status, body),
    };
    let primary_bot = match thread_owner {
        Some(owner) => std::borrow::Cow::Owned(owner),
        None => crate::services::message_outbox::delivery_bot_for_target_session(
            &row.target,
            &row.bot,
            row.session_key.as_deref(),
        ),
    };
    let attempt =
        DeliveryAttempt::from(deliver_with_bot(registry, pg_pool, row, primary_bot.as_ref()).await);
    let (status, error) = attempt.response();
    if row.source == "headless_turn" && status == "409 Conflict" {
        if let Err(error) = sqlx::query("UPDATE message_outbox SET status='held',error=$2,claim_owner=NULL,claimed_at=NULL WHERE id=$1 AND status='processing' AND claim_owner=$3 AND claimed_at=$4")
            .bind(row.id).bind(format!("output origin withheld: {error}")).bind(&row.claim_owner).bind(row.claimed_at)
            .execute(pg_pool).await {
            return DeliveryAttempt::Attempted("503 Service Unavailable".into(), error.to_string());
        }
    }
    if !should_fallback_to_notify(
        status,
        primary_bot.as_ref(),
        &row.source,
        row.reason_code.as_deref(),
    ) {
        return attempt;
    }

    tracing::warn!(
        outbox_id = row.id,
        source = row.source,
        reason_code = row.reason_code.as_deref(),
        primary_status = status,
        primary_error = %error,
        "actionable ops alert command delivery failed; falling back to notify bot"
    );
    deliver_with_bot(
        registry,
        pg_pool,
        row,
        crate::domain::bot_role::UtilityBotRole::Notify.alias(),
    )
    .await
    .into()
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

    #[tokio::test]
    async fn non_mailbox_outbox_skips_remote_ownership_lookup() {
        let pool = sqlx::PgPool::connect_lazy("postgres://127.0.0.1:1/unused").unwrap();
        pool.close().await;
        let registry = super::HealthRegistry::new();
        let mut row = super::PendingMessageOutboxRow {
            id: 1,
            target: "channel:42".into(),
            content: "test".into(),
            bot: "notify".into(),
            source: "merge-automation".into(),
            reason_code: None,
            session_key: None,
            retry_count: 0,
            attachment: Ok(None),
            claim_owner: "fixture".into(),
            claimed_at: chrono::Utc::now(),
        };
        assert_eq!(
            super::deliver(&registry, &pool, &row).await.response().0,
            "retired_source"
        );
        row.reason_code = Some("remote_agent.reply".into());
        assert_eq!(
            super::deliver(&registry, &pool, &row).await.response().0,
            "503 Service Unavailable"
        );
    }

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
            crate::domain::bot_role::UtilityBotRole::canonical_alias("announce"),
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        ));
        assert!(!should_fallback_to_notify(
            "200 OK",
            "command",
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
            "command",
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
        assert!(crate::services::discord::turn_admission::has_non_turn_provenance(&routine));
        let marked = delivery_content(
            "watchdog alert",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        );
        assert!(crate::services::discord::turn_admission::has_non_turn_provenance(&marked));
        assert_eq!(
            delivery_content("handoff", "lifecycle_notifier", Some("runtime_started")),
            "handoff"
        );
    }
}
