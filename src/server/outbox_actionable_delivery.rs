use sqlx::PgPool;

use super::PendingMessageOutboxRow;
use crate::domain::outbound::outbox::source::RETIRED_SEND_SOURCES;
use crate::services::chat::outbound::send_gate::{ManualDeliveryAttempt, attempt_manual_delivery};
use crate::services::chat::status::HealthRegistry;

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
    status != "200 OK"
        && primary_bot == crate::services::message_outbox::ACTIONABLE_OPS_ALERT_BOT
        && crate::services::message_outbox::is_actionable_ops_alert(source, reason_code)
}

fn delivery_content(content: &str, source: &str, reason_code: Option<&str>) -> String {
    if (source, reason_code) == ("system", Some("project_engine")) {
        return crate::domain::outbound::alert_origin::prepend_operational_alert_origin(
            "일감을 진행하지 못했어요. 프로젝트에서 대기 중인 일감과 결정 글을 확인해 주세요.",
        );
    }
    if crate::services::message_outbox::is_non_turn_operational_alert(source, reason_code) {
        crate::domain::outbound::alert_origin::prepend_operational_alert_origin(content)
    } else {
        content.to_string()
    }
}

pub(super) fn delivery_options(
    row: &PendingMessageOutboxRow,
) -> Result<crate::services::chat::outbound::send_gate::ManualOutboundOptions, &'static str> {
    Ok(
        crate::services::chat::outbound::send_gate::ManualOutboundOptions {
            allow_unbound_internal_channel: true,
            trusted_internal_outbox: true,
            channel_owner_provider: if row.source
                == crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE
                && row.reason_code.as_deref() == Some("lifecycle.background_task_complete")
            {
                Some(
                    crate::domain::provider::ProviderKind::from_str(&row.bot)
                        .ok_or("background completion requires its provider bot")?,
                )
            } else {
                None
            },
            ..Default::default()
        },
    )
}

fn notice_title(row: &PendingMessageOutboxRow) -> Option<&'static str> {
    let session = row.session_key.as_deref().unwrap_or_default();
    let origin = session
        .strip_prefix("tui_o:")
        .and_then(|s| s.split(':').next());
    Some(match (row.source.as_str(), row.reason_code.as_deref()?) {
        ("queue_overflow_notice", "queue_overflow.evict") => "대기열 가득 참",
        ("retained_input_notice", "retained.unconfirmed" | "refused.readiness_unproven")
        | ("retained_input_notice", "provider.exit" | "pending.unproven") => "입력 보관",
        ("lifecycle_notifier", "external.unavailable" | "external.waiting")
        | ("lifecycle_notifier", "external.unbound")
        | ("routing_transition", "routing.to_peer" | "routing.to_home") => "연결 준비",
        ("system", "remote_agent.registration_failed") => "접수 실패",
        ("lifecycle_notifier", "intake.forward_exhausted") => "전달 실패",
        ("system", "remote_agent.timeout") => "답변 기한 만료",
        ("system", "remote_agent.delivery_unknown") => "접수 확인",
        ("lifecycle_notifier", "lifecycle.session_resume_failed") => "새 대화",
        ("tui_o_alarm", code)
            if origin? == row.target.strip_prefix("channel:")?
                && crate::services::tui_o::alarm::user_alarm(
                    code.strip_prefix("tui_o.writer_alarm.")?,
                ) =>
        {
            "출력 정지"
        }
        ("system", "project_done") => "프로젝트 완료",
        ("system", "project_engine") => "일감 점검",
        ("routine-runtime", "routine_paused" | "routine_paused_stale") => "예약 작업 정지",
        ("routine-runtime", "routine_run_attention" | "routine_consecutive_failures") => {
            "예약 작업 확인"
        }
        ("lifecycle_notifier", "effort.restart_interrupted") => "설정 적용",
        _ => return None,
    })
}

async fn deliver_with_bot(
    registry: &HealthRegistry,
    pg_pool: &PgPool,
    row: &PendingMessageOutboxRow,
    bot: &str,
    marked: Option<(crate::domain::provider::ProviderKind, &str)>,
) -> ManualDeliveryAttempt {
    let mut options = match delivery_options(row) {
        Ok(options) => options,
        Err(error) => return Err(("400 Bad Request", error.to_string())),
    };
    let (correlation_id, semantic_event_id) = row.delivery_ids();
    let title = notice_title(row);

    let session = marked.is_some();
    let display = marked.and_then(|(owner, text)| {
        options.channel_owner_provider = Some(owner);
        title.is_none().then_some(text)
    });
    let reason = row.reason_code.as_deref();
    let content = match display {
        None => delivery_content(&row.content, &row.source, reason),
        Some(text)
            if crate::services::message_outbox::is_non_turn_operational_alert(
                &row.source,
                reason,
            ) =>
        {
            crate::domain::outbound::alert_origin::prepend_inline_operational_alert_origin(text)
        }
        Some(text) => text.into(),
    };
    let delivery = attempt_manual_delivery(
        registry,
        Some(pg_pool),
        (&row.target, &content, &row.source, bot),
        (
            title.filter(|_| crate::domain::message_split::discord_message_units(&content) <= 2000),
            Some(crate::domain::outbound::key::ManualOutboundDeliveryId {
                correlation_id: &correlation_id,
                semantic_event_id: &semantic_event_id,
            }),
        ),
        options,
    );
    if session {
        delivery.await
    } else {
        adk_runtime::services::observability::ops_alerts::untracked(delivery).await
    }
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
    if status.starts_with("403 ")
        || status.starts_with("422 ")
        || retired(row)
        || (row.source == crate::services::cluster::intake_router_hook::owner_record::event::SOURCE
            && status == routing_notice::UNRESOLVED)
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
            claim_owner: "fixture".into(),
            claimed_at: chrono::Utc::now(),
        };
        let options = super::delivery_options(&row).unwrap();
        assert_eq!(
            options.channel_owner_provider,
            Some(crate::domain::provider::ProviderKind::Claude)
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
