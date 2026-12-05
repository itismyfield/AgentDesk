use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnEventMeta {
    pub kind: &'static str,
    pub severity: TurnEventSeverity,
    pub persist: bool,
    pub notify_user: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEventSeverity {
    Info,
    Warn,
}

impl TurnEventSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryContextDetails {
    pub source: String,
    pub message_count: usize,
    pub max_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryDetails {
    pub reason: String,
    pub recovery_action: String,
    pub previous_session_key: Option<String>,
    pub recovered_session_key: Option<String>,
    pub recovery: Option<RecoveryContextDetails>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextCompactionDetails {
    pub before_pct: u64,
    pub after_pct: Option<u64>,
    pub preserved_sections: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCancellationDetails {
    pub reason: String,
    pub surface: String,
    pub lifecycle_path: String,
    pub tmux_killed: bool,
    pub inflight_cleared: bool,
    pub queue_depth: Option<usize>,
    pub queue_preserved: Option<bool>,
    pub termination_recorded: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub emitted_no_op: bool,
}

impl TurnCancellationDetails {
    #[allow(clippy::too_many_arguments)]
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(
        reason: &str,
        surface: &str,
        lifecycle_path: &str,
        tmux_killed: bool,
        inflight_cleared: bool,
        queue_depth: Option<usize>,
        queue_preserved: Option<bool>,
        termination_recorded: bool,
    ) -> Self {
        Self::new_with_no_op(
            reason,
            surface,
            lifecycle_path,
            tmux_killed,
            inflight_cleared,
            queue_depth,
            queue_preserved,
            termination_recorded,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_no_op(
        reason: &str,
        surface: &str,
        lifecycle_path: &str,
        tmux_killed: bool,
        inflight_cleared: bool,
        queue_depth: Option<usize>,
        queue_preserved: Option<bool>,
        termination_recorded: bool,
        emitted_no_op: bool,
    ) -> Self {
        Self {
            reason: non_empty_or(reason, "unspecified").to_string(),
            surface: normalize_label(surface, "unknown"),
            lifecycle_path: non_empty_or(lifecycle_path, "unknown").to_string(),
            tmux_killed,
            inflight_cleared,
            queue_depth,
            queue_preserved,
            termination_recorded,
            emitted_no_op,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStrategyDetails {
    pub reason: String,
    pub provider_session_id: Option<String>,
    pub fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_message_count: Option<usize>,
    /// The provider execution whose own start proved a process resume; its idempotency key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_nonce: Option<String>,
}

impl SessionStrategyDetails {
    pub fn fresh(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            provider_session_id: None,
            fingerprint: None,
            recovery_message_count: None,
            execution_nonce: None,
        }
    }

    pub fn fresh_with_recovery(reason: impl Into<String>, recovery_message_count: usize) -> Self {
        Self {
            reason: reason.into(),
            provider_session_id: None,
            fingerprint: None,
            recovery_message_count: Some(recovery_message_count),
            execution_nonce: None,
        }
    }

    pub fn resumed(reason: impl Into<String>, provider_session_id: &str) -> Self {
        Self {
            reason: reason.into(),
            provider_session_id: Some(provider_session_id.to_string()),
            fingerprint: Some(provider_session_fingerprint(provider_session_id)),
            recovery_message_count: None,
            execution_nonce: None,
        }
    }
}

pub fn provider_session_fingerprint(provider_session_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(provider_session_id.as_bytes());
    let digest = hasher.finalize();
    format!("{digest:x}").chars().take(16).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEvent {
    SessionFresh(SessionStrategyDetails),
    SessionResumed(SessionStrategyDetails),
    SessionResumeFailedWithRecovery(RecoveryDetails),
    ContextCompacted(ContextCompactionDetails),
}

impl TurnEvent {
    pub const SESSION_FRESH_PERSIST: bool = true;
    pub const SESSION_FRESH_NOTIFY_USER: bool = false;
    pub const SESSION_RESUMED_PERSIST: bool = true;
    pub const SESSION_RESUMED_NOTIFY_USER: bool = false;
    pub const SESSION_RESUME_FAILED_WITH_RECOVERY_PERSIST: bool = true;
    pub const SESSION_RESUME_FAILED_WITH_RECOVERY_NOTIFY_USER: bool = true;
    pub const CONTEXT_COMPACTED_PERSIST: bool = true;
    pub const CONTEXT_COMPACTED_NOTIFY_USER: bool = true;

    pub const SESSION_FRESH_META: TurnEventMeta = TurnEventMeta {
        kind: "session_fresh",
        severity: TurnEventSeverity::Info,
        persist: Self::SESSION_FRESH_PERSIST,
        notify_user: Self::SESSION_FRESH_NOTIFY_USER,
    };
    pub const SESSION_RESUMED_META: TurnEventMeta = TurnEventMeta {
        kind: "session_resumed",
        severity: TurnEventSeverity::Info,
        persist: Self::SESSION_RESUMED_PERSIST,
        notify_user: Self::SESSION_RESUMED_NOTIFY_USER,
    };
    pub const SESSION_RESUME_FAILED_WITH_RECOVERY_META: TurnEventMeta = TurnEventMeta {
        kind: "session_resume_failed_with_recovery",
        severity: TurnEventSeverity::Warn,
        persist: Self::SESSION_RESUME_FAILED_WITH_RECOVERY_PERSIST,
        notify_user: Self::SESSION_RESUME_FAILED_WITH_RECOVERY_NOTIFY_USER,
    };
    pub const CONTEXT_COMPACTED_META: TurnEventMeta = TurnEventMeta {
        kind: "context_compacted",
        severity: TurnEventSeverity::Info,
        persist: Self::CONTEXT_COMPACTED_PERSIST,
        notify_user: Self::CONTEXT_COMPACTED_NOTIFY_USER,
    };

    pub const fn meta(&self) -> TurnEventMeta {
        match self {
            Self::SessionFresh(_) => Self::SESSION_FRESH_META,
            Self::SessionResumed(_) => Self::SESSION_RESUMED_META,
            Self::SessionResumeFailedWithRecovery(_) => {
                Self::SESSION_RESUME_FAILED_WITH_RECOVERY_META
            }
            Self::ContextCompacted(_) => Self::CONTEXT_COMPACTED_META,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn details_json_for_test(&self) -> Value {
        self.details_json()
    }

    pub(crate) fn details_json(&self) -> Value {
        match self {
            Self::SessionResumeFailedWithRecovery(details) => {
                serde_json::to_value(details).unwrap_or_else(|_| json!({}))
            }
            Self::ContextCompacted(details) => json!({
                "before_pct": details.before_pct,
                "after_pct": details.after_pct,
                "preserved_sections": details.preserved_sections,
            }),
            Self::SessionFresh(details) | Self::SessionResumed(details) => {
                serde_json::to_value(details).unwrap_or_else(|_| json!({}))
            }
        }
    }

    pub const fn notification_reason_code(&self) -> Option<&'static str> {
        match self {
            Self::SessionFresh(_) => None,
            Self::SessionResumed(_) => None,
            Self::SessionResumeFailedWithRecovery(_) => Some("lifecycle.session_resume_failed"),
            Self::ContextCompacted(_) => Some("lifecycle.context_compacted"),
        }
    }

    pub fn notification_content(&self) -> Option<String> {
        match self {
            Self::SessionFresh(_) => None,
            Self::SessionResumed(_) => None,
            Self::SessionResumeFailedWithRecovery(details) => {
                let reason = non_empty_or(&details.reason, "공급자 응답 요약이 없습니다.");
                let recovery = match non_empty_or(&details.recovery_action, "복구 정보가 없습니다.")
                {
                    "fresh_session_with_discord_history_context" => {
                        "최근 Discord 대화를 새 세션에 이어 붙일 예정입니다."
                    }
                    "fresh_session_without_recovery_context" => {
                        "최근 Discord 대화를 복구하지 못했습니다."
                    }
                    action => action,
                };
                let notice = format!(
                    "♻️ 이전 대화를 이어가지 못했습니다. {recovery} 이전 맥락이 빠졌다면 보충해 주세요. 사유는 다음과 같습니다. {reason}"
                );
                Some(notice.split_whitespace().collect::<Vec<_>>().join(" "))
            }
            Self::ContextCompacted(details) => {
                let after = details
                    .after_pct
                    .map(|value| format!("{value}%"))
                    .unwrap_or_else(|| "확인 중".to_string());
                Some(format!(
                    "📦 컨텍스트 자동 압축\n이전 {}% → 이후 {}\n보존: Goal / Progress / Decisions / Files / Next",
                    details.before_pct, after
                ))
            }
        }
    }
}

fn non_empty_or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        fallback
    } else {
        trimmed
    }
}

fn normalize_label(value: &str, fallback: &str) -> String {
    // Most callers pass static labels; keep this defensive so future ad-hoc
    // surfaces do not fragment analytics with whitespace/case variants.
    let normalized: String = non_empty_or(value, fallback)
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let normalized = normalized
        .split('_')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    non_empty_or(&normalized, fallback).to_string()
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnLifecycleEmit {
    pub turn_id: String,
    pub channel_id: String,
    pub session_key: Option<String>,
    pub dispatch_id: Option<String>,
    pub event: TurnEvent,
    pub summary: String,
}

impl TurnLifecycleEmit {
    pub fn new(
        turn_id: impl Into<String>,
        channel_id: impl Into<String>,
        event: TurnEvent,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            turn_id: turn_id.into(),
            channel_id: channel_id.into(),
            session_key: None,
            dispatch_id: None,
            event,
            summary: summary.into(),
        }
    }

    pub fn session_key(mut self, session_key: impl Into<String>) -> Self {
        self.session_key = Some(session_key.into());
        self
    }

    pub fn dispatch_id(mut self, dispatch_id: impl Into<String>) -> Self {
        self.dispatch_id = Some(dispatch_id.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnLifecyclePersistedEvent {
    pub id: i64,
    pub kind: String,
    pub severity: String,
    pub notify_user: bool,
    pub notification_enqueued: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LatestSessionLifecycleEvent {
    pub kind: String,
    pub details_json: Value,
}

pub async fn emit_turn_lifecycle(
    pool: &PgPool,
    event: TurnLifecycleEmit,
) -> Result<Option<TurnLifecyclePersistedEvent>> {
    let meta = event.event.meta();
    if !meta.persist {
        return Ok(None);
    }

    let details_json = event.event.details_json();
    let details_text = serde_json::to_string(&details_json)
        .map_err(|error| anyhow!("serialize turn lifecycle details: {error}"))?;

    // A process resume is keyed by its execution: the check and the insert are one statement
    // under the nonce's lock, so no failed or concurrent read can add a second row.
    let once = match &event.event {
        TurnEvent::SessionResumed(details) => details.execution_nonce.clone(),
        _ => None,
    };
    let insert_error = |error: sqlx::Error| anyhow!("insert turn_lifecycle_events: {error}");
    let mut tx = pool.begin().await.map_err(insert_error)?;
    if let Some(nonce) = &once {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
            .bind(format!("turn_lifecycle:session_resumed:{nonce}"))
            .execute(&mut *tx)
            .await
            .map_err(insert_error)?;
    }
    let row = sqlx::query(
        "INSERT INTO turn_lifecycle_events (
            turn_id,
            channel_id,
            session_key,
            dispatch_id,
            kind,
            severity,
            summary,
            details_json
         ) SELECT $1, $2, $3, $4, $5, $6, $7, CAST($8 AS jsonb)
         WHERE $9::text IS NULL OR NOT EXISTS (
             SELECT 1 FROM turn_lifecycle_events
             WHERE channel_id = $2 AND kind = $5 AND details_json->>'executionNonce' = $9)
         RETURNING id, kind, severity",
    )
    .bind(&event.turn_id)
    .bind(&event.channel_id)
    .bind(&event.session_key)
    .bind(&event.dispatch_id)
    .bind(meta.kind)
    .bind(meta.severity.as_str())
    .bind(&event.summary)
    .bind(&details_text)
    .bind(&once)
    .fetch_optional(&mut *tx)
    .await
    .map_err(insert_error)?;
    tx.commit().await.map_err(insert_error)?;
    let Some(row) = row else {
        return Ok(None);
    };

    let notification_enqueued = if meta.notify_user {
        let reason_code = event.event.notification_reason_code().ok_or_else(|| {
            anyhow!("turn lifecycle event marked notify_user without reason_code")
        })?;
        let content = event
            .event
            .notification_content()
            .ok_or_else(|| anyhow!("turn lifecycle event marked notify_user without content"))?;
        let target = notification_target(&event.channel_id);
        Some(
            crate::services::message_outbox::enqueue_lifecycle_notification_pg(
                pool,
                &target,
                None,
                reason_code,
                &content,
            )
            .await
            .map_err(|error| anyhow!("enqueue turn lifecycle notification: {error}"))?,
        )
    } else {
        None
    };

    Ok(Some(TurnLifecyclePersistedEvent {
        id: row
            .try_get::<i64, _>("id")
            .map_err(|error| anyhow!("decode turn lifecycle id: {error}"))?,
        kind: row
            .try_get::<String, _>("kind")
            .map_err(|error| anyhow!("decode turn lifecycle kind: {error}"))?,
        severity: row
            .try_get::<String, _>("severity")
            .map_err(|error| anyhow!("decode turn lifecycle severity: {error}"))?,
        notify_user: meta.notify_user,
        notification_enqueued,
    }))
}

pub async fn load_latest_session_lifecycle_event(
    pool: &PgPool,
    channel_id: &str,
    turn_id: &str,
) -> Result<Option<LatestSessionLifecycleEvent>> {
    let row = sqlx::query(
        "SELECT kind, details_json
         FROM turn_lifecycle_events
         WHERE channel_id = $1
           AND turn_id = $2
           AND kind IN (
               'session_fresh',
               'session_resumed',
               'session_resume_failed_with_recovery'
           )
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(channel_id)
    .bind(turn_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| anyhow!("load latest session lifecycle event: {error}"))?;

    let Some(row) = row else {
        return Ok(None);
    };

    Ok(Some(LatestSessionLifecycleEvent {
        kind: row
            .try_get::<String, _>("kind")
            .map_err(|error| anyhow!("decode session lifecycle kind: {error}"))?,
        details_json: row
            .try_get::<Value, _>("details_json")
            .map_err(|error| anyhow!("decode session lifecycle details_json: {error}"))?,
    }))
}

fn notification_target(channel_id: &str) -> String {
    let channel_id = channel_id.trim();
    if channel_id.starts_with("channel:") {
        channel_id.to_string()
    } else {
        format!("channel:{channel_id}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestPostgresDb {
        _lock: crate::db::postgres::PostgresTestLifecycleGuard,
        admin_url: String,
        database_name: String,
        database_url: String,
    }

    impl TestPostgresDb {
        async fn create() -> Self {
            let lock = crate::db::postgres::lock_test_lifecycle();
            let base = crate::db::postgres::postgres_test_database_url_base()
                .expect("POSTGRES_TEST_DATABASE_URL_BASE required for turn_lifecycle tests"); // agentdesk-audit: allow-unwrap — test-only fixture: a missing or unreachable PostgreSQL fails the test instead of passing silently
            let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "postgres".to_string());
            let admin_url = format!("{base}/{admin_db}");
            let database_name =
                format!("agentdesk_turn_lifecycle_{}", uuid::Uuid::new_v4().simple());
            let database_url = format!("{base}/{database_name}");
            if let Err(error) = crate::db::postgres::create_test_database(
                &admin_url,
                &database_name,
                "turn_lifecycle tests",
            )
            .await
            {
                panic!("turn_lifecycle tests: create test database: {error}");
            }

            Self {
                _lock: lock,
                admin_url,
                database_name,
                database_url,
            }
        }

        async fn connect_and_migrate(&self) -> Result<PgPool> {
            crate::db::postgres::connect_test_pool_and_migrate(
                &self.database_url,
                "turn_lifecycle tests",
            )
            .await
            .map_err(|error| anyhow!("{error}"))
        }

        async fn drop(self) {
            if let Err(error) = crate::db::postgres::drop_test_database(
                &self.admin_url,
                &self.database_name,
                "turn_lifecycle tests",
            )
            .await
            {
                eprintln!("[turn_lifecycle tests] drop failed: {error}");
            }
        }
    }

    #[test]
    fn turn_event_metadata_is_compile_time_constant_backed() {
        assert!(TurnEvent::SESSION_FRESH_PERSIST);
        assert!(!TurnEvent::SESSION_FRESH_NOTIFY_USER);
        assert!(!TurnEvent::SESSION_RESUMED_NOTIFY_USER);
        assert!(TurnEvent::SESSION_RESUME_FAILED_WITH_RECOVERY_NOTIFY_USER);
        assert!(TurnEvent::CONTEXT_COMPACTED_NOTIFY_USER);

        let recovery = TurnEvent::SessionResumeFailedWithRecovery(RecoveryDetails {
            reason: "missing session transcript".to_string(),
            recovery_action: "fresh_session".to_string(),
            previous_session_key: Some("old-session".to_string()),
            recovered_session_key: Some("new-session".to_string()),
            recovery: None,
        });
        assert_eq!(
            recovery.meta(),
            TurnEvent::SESSION_RESUME_FAILED_WITH_RECOVERY_META
        );
        assert_eq!(recovery.meta().severity, TurnEventSeverity::Warn);
        assert!(recovery.details_json()["recovery"].is_null());
    }

    #[test]
    fn normalize_label_collapses_future_ad_hoc_surface_variants() {
        assert_eq!(normalize_label("", "unknown"), "unknown");
        assert_eq!(normalize_label(" --- ", "unknown"), "unknown");
        assert_eq!(
            normalize_label("Queue API Cancel", "unknown"),
            "queue_api_cancel"
        );
        assert_eq!(
            normalize_label("__queue--api  cancel__", "unknown"),
            "queue_api_cancel"
        );
        assert_eq!(
            normalize_label("queue_cancel_preserve", "unknown"),
            "queue_cancel_preserve"
        );
    }

    #[test]
    fn turn_event_notification_policy_and_copy_match_lifecycle_contract() {
        let fresh = TurnEvent::SessionFresh(SessionStrategyDetails::fresh("first_turn"));
        assert_eq!(fresh.notification_reason_code(), None);
        assert_eq!(fresh.notification_content(), None);
        assert_eq!(fresh.details_json()["reason"], "first_turn");
        assert!(fresh.details_json().get("recoveryMessageCount").is_none());

        let fresh_with_recovery = TurnEvent::SessionFresh(
            SessionStrategyDetails::fresh_with_recovery("idle_timeout", 5),
        );
        let recovery_details = fresh_with_recovery.details_json();
        assert_eq!(recovery_details["reason"], "idle_timeout");
        assert_eq!(recovery_details["recoveryMessageCount"], 5);

        let resumed = TurnEvent::SessionResumed(SessionStrategyDetails::resumed(
            "db_provider_session_restored",
            "provider-session-123",
        ));
        assert_eq!(resumed.notification_reason_code(), None);
        assert_eq!(resumed.notification_content(), None);
        let resumed_details = resumed.details_json();
        assert_eq!(resumed_details["reason"], "db_provider_session_restored");
        assert_eq!(resumed_details["providerSessionId"], "provider-session-123");
        assert_eq!(
            resumed_details["fingerprint"],
            provider_session_fingerprint("provider-session-123")
        );

        let recovery = TurnEvent::SessionResumeFailedWithRecovery(RecoveryDetails {
            reason: "provider rejected\nresume token".to_string(),
            recovery_action: "fresh_session_with_discord_history_context".to_string(),
            previous_session_key: None,
            recovered_session_key: Some("agentdesk-new".to_string()),
            recovery: Some(RecoveryContextDetails {
                source: "discord_recent_messages".to_string(),
                message_count: 10,
                max_chars: 300,
            }),
        });
        assert_eq!(
            recovery.notification_reason_code(),
            Some("lifecycle.session_resume_failed")
        );
        let notice = recovery.notification_content().expect("resume notice");
        assert_eq!(notice.lines().count(), 1, "{notice:?}");
        assert!(notice.contains("최근 Discord 대화를 새 세션에 이어 붙일 예정입니다."));
        assert!(notice.contains("provider rejected resume token"));

        let unavailable = TurnEvent::SessionResumeFailedWithRecovery(RecoveryDetails {
            reason: "failed to fetch Discord history".to_string(),
            recovery_action: "fresh_session_without_recovery_context".to_string(),
            previous_session_key: None,
            recovered_session_key: None,
            recovery: None,
        });
        let notice = unavailable.notification_content().expect("resume notice");
        assert_eq!(notice.lines().count(), 1, "{notice:?}");
        assert!(notice.contains("최근 Discord 대화를 복구하지 못했습니다."));
        assert!(notice.contains("이전 맥락이 빠졌다면 보충해 주세요."));
        assert!(notice.contains("failed to fetch Discord history"));

        let compacted = TurnEvent::ContextCompacted(ContextCompactionDetails {
            before_pct: 91,
            after_pct: Some(37),
            preserved_sections: vec![
                "Goal".to_string(),
                "Progress".to_string(),
                "Decisions".to_string(),
                "Files".to_string(),
                "Next".to_string(),
            ],
        });
        let compacted_details = compacted.details_json();
        assert_eq!(compacted_details["before_pct"], 91);
        assert_eq!(compacted_details["after_pct"], 37);
        assert_eq!(
            compacted_details["preserved_sections"],
            json!(["Goal", "Progress", "Decisions", "Files", "Next"])
        );
        assert_eq!(
            compacted.notification_reason_code(),
            Some("lifecycle.context_compacted")
        );
        assert_eq!(
            compacted.notification_content().as_deref(),
            Some(
                "📦 컨텍스트 자동 압축\n이전 91% → 이후 37%\n보존: Goal / Progress / Decisions / Files / Next"
            )
        );

        let compacted_unknown_after = TurnEvent::ContextCompacted(ContextCompactionDetails {
            before_pct: 91,
            after_pct: None,
            preserved_sections: vec![
                "Goal".to_string(),
                "Progress".to_string(),
                "Decisions".to_string(),
                "Files".to_string(),
                "Next".to_string(),
            ],
        });
        let unknown_details = compacted_unknown_after.details_json();
        assert_eq!(unknown_details["before_pct"], 91);
        assert!(unknown_details["after_pct"].is_null());
        assert_eq!(
            compacted_unknown_after.notification_content().as_deref(),
            Some(
                "📦 컨텍스트 자동 압축\n이전 91% → 이후 확인 중\n보존: Goal / Progress / Decisions / Files / Next"
            )
        );
    }

    // PG-backed tests; the three pure siblings stay in this parent module.
    #[cfg(test)]
    mod turn_lifecycle_pg_tests {
        use super::*;

        #[tokio::test]
        async fn emit_turn_lifecycle_persists_round_trip() -> Result<()> {
            let pg_db = TestPostgresDb::create().await;
            let pool = pg_db.connect_and_migrate().await?;

            let persisted = emit_turn_lifecycle(
                &pool,
                TurnLifecycleEmit::new(
                    "discord:42:420",
                    "42",
                    TurnEvent::SessionResumeFailedWithRecovery(RecoveryDetails {
                        reason: "session transcript missing".to_string(),
                        recovery_action: "start fresh session".to_string(),
                        previous_session_key: Some("agentdesk-old".to_string()),
                        recovered_session_key: Some("agentdesk-new".to_string()),
                        recovery: Some(RecoveryContextDetails {
                            source: "discord_recent_messages".to_string(),
                            message_count: 7,
                            max_chars: 300,
                        }),
                    }),
                    "resume failed; started fresh session",
                )
                .session_key("agentdesk-new")
                .dispatch_id("dispatch-123"),
            )
            .await?
            .expect("event should persist");

            assert_eq!(persisted.kind, "session_resume_failed_with_recovery");
            assert_eq!(persisted.severity, "warn");
            assert!(persisted.notify_user);
            assert_eq!(persisted.notification_enqueued, Some(true));

            let row = sqlx::query(
            "SELECT turn_id, channel_id, session_key, dispatch_id, kind, severity, summary, details_json
             FROM turn_lifecycle_events
             WHERE id = $1",
        )
        .bind(persisted.id)
        .fetch_one(&pool)
        .await?;

            assert_eq!(row.try_get::<String, _>("turn_id")?, "discord:42:420");
            assert_eq!(row.try_get::<String, _>("channel_id")?, "42");
            assert_eq!(
                row.try_get::<Option<String>, _>("session_key")?,
                Some("agentdesk-new".to_string())
            );
            assert_eq!(
                row.try_get::<Option<String>, _>("dispatch_id")?,
                Some("dispatch-123".to_string())
            );
            assert_eq!(
                row.try_get::<String, _>("kind")?,
                "session_resume_failed_with_recovery"
            );
            assert_eq!(row.try_get::<String, _>("severity")?, "warn");
            assert_eq!(
                row.try_get::<String, _>("summary")?,
                "resume failed; started fresh session"
            );
            let details = row.try_get::<Value, _>("details_json")?;
            assert_eq!(details["reason"], "session transcript missing");
            assert_eq!(details["recoveryAction"], "start fresh session");
            assert_eq!(details["previousSessionKey"], "agentdesk-old");
            assert_eq!(details["recoveredSessionKey"], "agentdesk-new");
            assert_eq!(details["recovery"]["source"], "discord_recent_messages");
            assert_eq!(details["recovery"]["messageCount"], 7);
            assert_eq!(details["recovery"]["maxChars"], 300);

            let outbox = sqlx::query(
                "SELECT target, content, bot, source, reason_code, session_key
             FROM message_outbox
             ORDER BY id ASC",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(outbox.try_get::<String, _>("target")?, "channel:42");
            assert_eq!(outbox.try_get::<String, _>("bot")?, "notify");
            assert_eq!(
                outbox.try_get::<String, _>("source")?,
                crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE
            );
            assert_eq!(
                outbox.try_get::<Option<String>, _>("reason_code")?,
                Some("lifecycle.session_resume_failed".to_string())
            );
            assert_eq!(
                outbox.try_get::<Option<String>, _>("session_key")?,
                Some("channel:42".to_string())
            );
            let content = outbox.try_get::<String, _>("content")?;
            assert!(content.contains("♻️ 이전 대화를 이어가지 못했습니다."));
            assert!(content.contains("사유는 다음과 같습니다. session transcript missing"));
            assert!(content.contains("start fresh session"));

            pool.close().await;
            pg_db.drop().await;
            Ok(())
        }

        #[tokio::test]
        async fn emit_turn_lifecycle_enqueues_expected_notifications_and_dedupes() -> Result<()> {
            let pg_db = TestPostgresDb::create().await;
            let pool = pg_db.connect_and_migrate().await?;

            let fresh_first = emit_turn_lifecycle(
                &pool,
                TurnLifecycleEmit::new(
                    "discord:77:1",
                    "77",
                    TurnEvent::SessionFresh(SessionStrategyDetails::fresh("first_turn")),
                    "fresh session",
                )
                .session_key("session-a"),
            )
            .await?
            .expect("fresh event persists");
            assert!(!fresh_first.notify_user);
            assert_eq!(fresh_first.notification_enqueued, None);

            let fresh_duplicate = emit_turn_lifecycle(
                &pool,
                TurnLifecycleEmit::new(
                    "discord:77:2",
                    "77",
                    TurnEvent::SessionFresh(SessionStrategyDetails::fresh(
                        "no_cached_provider_session",
                    )),
                    "fresh session again",
                )
                .session_key("session-b"),
            )
            .await?
            .expect("duplicate fresh event still persists");
            assert_eq!(fresh_duplicate.notification_enqueued, None);

            let resumed = emit_turn_lifecycle(
                &pool,
                TurnLifecycleEmit::new(
                    "discord:77:3",
                    "77",
                    TurnEvent::SessionResumed(SessionStrategyDetails::resumed(
                        "runtime_cached_provider_session",
                        "provider-session-123",
                    )),
                    "session resumed",
                )
                .session_key("session-b"),
            )
            .await?
            .expect("resumed event persists");
            assert!(!resumed.notify_user);
            assert_eq!(resumed.notification_enqueued, None);

            let compacted = emit_turn_lifecycle(
                &pool,
                TurnLifecycleEmit::new(
                    "discord:77:4",
                    "77",
                    TurnEvent::ContextCompacted(ContextCompactionDetails {
                        before_pct: 88,
                        after_pct: Some(41),
                        preserved_sections: vec![
                            "Goal".to_string(),
                            "Progress".to_string(),
                            "Decisions".to_string(),
                            "Files".to_string(),
                            "Next".to_string(),
                        ],
                    }),
                    "context compacted",
                )
                .session_key("session-b"),
            )
            .await?
            .expect("compacted event persists");
            assert_eq!(compacted.notification_enqueued, Some(true));

            let rows = sqlx::query(
                "SELECT reason_code, content, source
             FROM message_outbox
             WHERE target = 'channel:77'
             ORDER BY id ASC",
            )
            .fetch_all(&pool)
            .await?;

            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].try_get::<Option<String>, _>("reason_code")?,
                Some("lifecycle.context_compacted".to_string())
            );
            assert!(
                rows[0]
                    .try_get::<String, _>("content")?
                    .contains("이전 88% → 이후 41%")
            );
            for row in rows {
                assert_eq!(
                    row.try_get::<String, _>("source")?,
                    crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE
                );
            }

            assert_eq!(
                crate::services::message_outbox::LIFECYCLE_NOTIFY_DEDUPE_TTL_SECS,
                5 * 60
            );

            pool.close().await;
            pg_db.drop().await;
            Ok(())
        }
    }
}
