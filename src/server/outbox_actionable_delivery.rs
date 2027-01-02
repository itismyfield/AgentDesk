use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::domain::outbound::outbox::source::RETIRED_SEND_SOURCES;
use crate::services::chat::outbound::send_gate::ManualDeliveryAttempt;
use crate::services::chat::status::HealthRegistry;
use session_notice::deliver_with_bot;

#[path = "outbox_actionable_delivery/routine_incident.rs"]
pub(super) mod routine_incident;
#[cfg(test)]
#[path = "outbox_actionable_delivery/routine_incident_pg_tests.rs"]
mod routine_incident_pg_tests;
#[path = "outbox_actionable_delivery/routing_notice.rs"]
pub(super) mod routing_notice;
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
    !matches!(status, "200 OK" | "409 Conflict")
        && primary_bot == crate::services::message_outbox::ACTIONABLE_OPS_ALERT_BOT
        && crate::services::message_outbox::is_actionable_ops_alert(source, reason_code)
}

fn retired(row: &PendingMessageOutboxRow) -> bool {
    RETIRED_SEND_SOURCES.contains(&row.source.as_str())
        || (row.source == "system" && row.reason_code.as_deref() == Some("workspace_ops_alert"))
}

pub(super) async fn deliver(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
) -> DeliveryAttempt {
    if retired(row) {
        return DeliveryAttempt::BeforePost("retired_source".into(), "retired_source".into());
    }
    if row
        .reason_code
        .as_deref()
        .is_some_and(|reason| reason.starts_with("remote_agent."))
    {
        return routing_notice::deliver_owned(registry, pg_pool, row)
            .await
            .unwrap_or_else(|(status, reason)| (status.into(), reason))
            .into();
    }
    if row.source == crate::services::message_outbox::routine_incident::DECISION_FOLLOWUP {
        use crate::services::chat::{decisions::followup::send, outbound::bot_http::clients};
        return send(registry, clients(registry), pg_pool, row.id, &row.content)
            .await
            .into();
    }
    if let Some(result) = crate::services::chat::outbound::recovery_notice::deliver(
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
        DeliveryAttempt::from(deliver_with_bot(registry, pg_pool, row, &primary_bot, None).await);
    let (status, error) = attempt.response();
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
        None,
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
    if status == crate::services::chat::delegation_card::UNCONFIRMED {
        return super::MessageOutboxFailureAction::Hold;
    }
    if status.starts_with("403 ")
        || status.starts_with("404 ")
        || status.starts_with("422 ")
        || retired(row)
        || (status == "409 Conflict"
            && row.source != crate::services::message_outbox::routine_incident::DECISION_FOLLOWUP)
    {
        super::MessageOutboxFailureAction::Fail {
            retry_count: row.retry_count,
        }
    } else {
        let action = super::message_outbox_failure_action(row.retry_count);
        match action {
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
    use super::session_notice::{delivery_content, delivery_options};
    use super::should_fallback_to_notify;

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
            claim_owner: "fixture".into(),
            claimed_at: chrono::Utc::now(),
        };
        let options = delivery_options(&row).unwrap();
        assert_eq!(
            options.channel_owner_provider,
            Some(crate::domain::provider::ProviderKind::Claude)
        );
        assert!(options.trusted_internal_outbox);
        assert_eq!(
            delivery_content(&row.content, &row.source, row.reason_code.as_deref()),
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
        for status in [
            "403 Forbidden",
            "404 Not Found",
            "409 Conflict",
            "422 Unprocessable Entity",
        ] {
            assert!(
                matches!(
                    super::failure_action(&row, status),
                    super::super::MessageOutboxFailureAction::Fail { retry_count: 0 }
                ),
                "{status}"
            );
        }
        assert!(matches!(
            super::failure_action(&row, "429 Too Many Requests"),
            super::super::MessageOutboxFailureAction::Retry { .. }
        ));
        row.bot = "notify".into();
        assert!(delivery_options(&row).is_err());
        row.reason_code = Some("runtime_started".into());
        assert!(
            delivery_options(&row)
                .unwrap()
                .channel_owner_provider
                .is_none()
        );
    }

    #[test]
    fn notify_fallback_requires_a_failed_actionable_announce_delivery() {
        assert!(should_fallback_to_notify(
            "422 Unprocessable Entity",
            "command",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        ));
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
        for (reason, content, title) in [
            ("routine_consecutive_failures", "### 날씨\n본문", "날씨"),
            ("routine_run_attention", "### 알림\n본문", "알림"),
            ("routine_run_attention", "###   \n본문", "예약 작업 확인"),
            ("routine_run_attention", "본문", "예약 작업 확인"),
            ("routine_paused", "본문", "예약 작업 멈춤"),
            ("routine_paused_stale", "본문", "예약 작업 멈춤"),
        ] {
            let row = super::PendingMessageOutboxRow {
                id: 1,
                target: String::new(),
                content: content.into(),
                bot: String::new(),
                source: "routine-runtime".into(),
                reason_code: Some(reason.into()),
                session_key: None,
                retry_count: 0,
                claim_owner: String::new(),
                claimed_at: chrono::DateTime::from_timestamp(1700000000, 0).unwrap(),
            };
            let (heading, body) = super::routing_notice::notice(&row).unwrap();
            assert_eq!(heading, format!("{title} · <t:1700000000:t>"));
            assert_eq!(body, "본문");
        }
        let routine = delivery_content(
            "루틴 실패 · 실행 이력 /routines",
            "routine-runtime",
            Some("routine_run_attention"),
        );
        assert!(crate::services::chat::turn_admission::has_non_turn_provenance(&routine));
        let marked = delivery_content(
            "watchdog alert",
            "dispatch_watchdog",
            Some("dispatch_stuck"),
        );
        assert!(crate::services::chat::turn_admission::has_non_turn_provenance(&marked));
        assert_eq!(
            delivery_content("handoff", "lifecycle_notifier", Some("runtime_started")),
            "handoff"
        );
    }
}
