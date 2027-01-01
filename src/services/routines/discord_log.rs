use anyhow::{Result, anyhow};
use serde::Serialize;
use sqlx::PgPool;
use std::sync::Arc;

use crate::domain::bot_role::UtilityBotRole;

use super::discord_port::{RoutineBotHttpPort, resolve_routine_thread_http};
use super::execution_mode::{AttentionTarget, attention_target, shown_name};
use super::provider_choice::{AgentProviderChannels, routine_thread_route};
use super::runtime::RoutineRunOutcome;
use super::store::{RoutineRecord, RoutineStore};
use super::text::compact;

#[cfg(any(test, feature = "test-support"))]
#[path = "discord_log/test_support.rs"]
pub mod bot_http_tests;
mod failure_alert;
mod presentation;
pub use failure_alert::failure_reason;
pub use presentation::resume_guidance;
mod thread_owner;
use thread_owner::thread_owner_bot;
pub use thread_owner::{ThreadOwnerUnread, routine_thread_delivery_bot};

type LogResult = std::result::Result<bool, String>;

enum LogDedupe {
    Standard,
    AlertTtl(i64),
    Persistent,
}

struct RoutineLogSubject<'a> {
    store: Option<&'a RoutineStore>,
    attention: AttentionTarget,
    routine: &'a RoutineRecord,
    thread_id: Option<String>,
}

impl<'a> RoutineLogSubject<'a> {
    fn new(
        store: &'a RoutineStore,
        routine: &'a RoutineRecord,
        attention: AttentionTarget,
    ) -> Self {
        let thread = attention == AttentionTarget::Thread;
        let id = routine
            .requester_thread_id
            .as_deref()
            .or(routine.discord_thread_id.as_deref());
        Self {
            store: thread.then_some(store),
            attention,
            routine,
            thread_id: id.filter(|_| thread).map(str::to_owned),
        }
    }
}

#[derive(Clone)]
pub struct RoutineDiscordLogger {
    pool: Arc<PgPool>,
    bot_http: Option<Arc<dyn RoutineBotHttpPort>>,
    failure_threshold: u32,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutineDiscordLogStatus {
    pub status: String,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning_code: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

impl RoutineDiscordLogger {
    pub fn new(pool: Arc<PgPool>, bot_http: Option<Arc<dyn RoutineBotHttpPort>>) -> Self {
        let failure_threshold = crate::config::RoutinesConfig::default().max_consecutive_failures;
        Self {
            pool,
            bot_http,
            failure_threshold,
        }
    }

    pub fn with_failure_threshold(mut self, threshold: u32) -> Self {
        self.failure_threshold = threshold;
        self
    }

    pub async fn log_routine_event_by_id(
        &self,
        store: &RoutineStore,
        routine_id: &str,
        event: RoutineLifecycleEvent,
    ) -> RoutineDiscordLogStatus {
        let reason_code = event.reason_code();
        let routine = match load_logged_routine(store, routine_id, reason_code).await {
            Ok(routine) => routine,
            Err(error) => return RoutineDiscordLogStatus::failed(error),
        };
        let attention = attention_target(
            routine.execution_mode.as_deref(),
            routine.requester_thread_id.is_some(),
        );
        if attention == AttentionTarget::None
            || attention == AttentionTarget::Channel && event != RoutineLifecycleEvent::Paused
        {
            return LogResult::Ok(false).into();
        }
        self.log_to_routine_target(
            RoutineLogSubject::new(store, &routine, attention),
            reason_code,
            &format!("routine:{routine_id}:{reason_code}"),
            &routine_lifecycle_message(&routine, event),
            LogDedupe::Standard,
        )
        .await
        .into()
    }

    pub async fn log_run_outcome(
        &self,
        store: &RoutineStore,
        outcome: &RoutineRunOutcome,
    ) -> RoutineDiscordLogStatus {
        let posted = self.post_run_notice(store, outcome).await;
        let skipped = posted == Ok(false);
        let status = RoutineDiscordLogStatus::from(posted);
        if !skipped {
            self.persist_run_log_status(store, &outcome.run_id, &status)
                .await;
        }
        status
    }

    pub async fn log_stale_paused(
        &self,
        store: &RoutineStore,
        routine: &RoutineRecord,
        paused_for_secs: i64,
        dedupe_ttl_secs: i64,
    ) -> RoutineDiscordLogStatus {
        let attention = attention_target(
            routine.execution_mode.as_deref(),
            routine.requester_thread_id.is_some(),
        );
        if attention == AttentionTarget::None {
            return LogResult::Ok(false).into();
        }
        let subject = RoutineLogSubject::new(store, routine, attention);
        if attention == AttentionTarget::Thread
            && subject
                .thread_id
                .as_deref()
                .and_then(parse_channel_id)
                .is_none()
        {
            tracing::warn!(
                routine_id = %routine.id,
                routine = %routine.name,
                paused_for_secs,
                "routine paused stall has no discord thread; logging instead of alerting"
            );
            return LogResult::Ok(false).into();
        }
        self.log_to_routine_target(
            subject,
            STALE_PAUSED_REASON_CODE,
            &stale_paused_session_key(&routine.id),
            &stale_paused_message(routine, paused_for_secs),
            LogDedupe::AlertTtl(dedupe_ttl_secs),
        )
        .await
        .into()
    }

    async fn log_to_routine_target(
        &self,
        subject: RoutineLogSubject<'_>,
        reason_code: &str,
        session_key: &str,
        content: &str,
        dedupe: LogDedupe,
    ) -> LogResult {
        use crate::services::message_outbox::{
            OutboxMessage, enqueue_outbox_pg,
            enqueue_outbox_pg_returning_id_with_persistent_dedupe, enqueue_outbox_pg_with_ttl,
        };
        let Some(target) = self.resolve_routine_log_target(&subject).await? else {
            return Ok(false);
        };
        let hint = presentation::resume_hint(subject.routine, &target.target);
        let content = format!("{content}{hint}");
        let message = OutboxMessage {
            target: &target.target,
            content: &content,
            bot: match dedupe {
                LogDedupe::AlertTtl(_) => crate::services::message_outbox::ACTIONABLE_OPS_ALERT_BOT,
                LogDedupe::Standard | LogDedupe::Persistent => &target.bot,
            },
            source: "routine-runtime",
            reason_code: Some(reason_code),
            session_key: Some(session_key),
        };
        match dedupe {
            LogDedupe::Standard => enqueue_outbox_pg(&self.pool, message).await.map(|_| ()),
            LogDedupe::AlertTtl(ttl) => enqueue_outbox_pg_with_ttl(&self.pool, message, ttl)
                .await
                .map(|_| ()),
            LogDedupe::Persistent => {
                enqueue_outbox_pg_returning_id_with_persistent_dedupe(&self.pool, message)
                    .await
                    .map(|_| ())
            }
        }
        .map_err(|error| format!("failed to enqueue routine discord log: {error}"))?;
        Ok(true)
    }

    async fn resolve_routine_log_target(
        &self,
        subject: &RoutineLogSubject<'_>,
    ) -> Result<Option<RoutineLogTarget>, String> {
        let thread = subject.thread_id.as_deref().and_then(parse_channel_id);
        let Some(agent) = subject
            .routine
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Ok(
                thread.map(|id| RoutineLogTarget::new(id, UtilityBotRole::Notify.alias().into()))
            );
        };
        if thread.is_none()
            && let (Some(store), Some(http)) = (subject.store, self.bot_http.as_deref())
        {
            match self
                .resolve_or_create_log_thread(store, http, subject, agent)
                .await
            {
                Ok(target) => return Ok(Some(target)),
                Err(error) => tracing::warn!(routine_id=subject.routine.id.as_str(), agent, %error,
                    "routine discord thread setup failed; falling back to agent primary channel"),
            }
        }
        let (channel_id, provider) =
            if thread.is_some() || subject.attention == AttentionTarget::Channel {
                let (_, route, _) =
                    routine_thread_route(&self.pool, subject.routine.id.as_str(), agent, None)
                        .await
                        .map_err(|e| e.to_string())?;
                let id = match thread {
                    Some(id) => id,
                    None => log_channel_id(agent, &route.channel)?,
                };
                (id, Some(route.provider))
            } else {
                let bindings = crate::db::agents::load_agent_channel_bindings_pg(&self.pool, agent)
                    .await
                    .map_err(|e| format!("load agent bindings for routine log {agent}: {e}"))?
                    .ok_or_else(|| format!("agent {agent} not found for routine log"))?;
                let channel = bindings.primary_channel().ok_or_else(|| {
                    format!("agent {agent} has no primary channel for routine log")
                })?;
                (
                    log_channel_id(agent, &channel)?,
                    bindings.resolved_primary_provider_kind(),
                )
            };
        let provider = provider.as_ref().map(|provider| provider.as_str());
        let candidates = routine_log_bot_candidates(provider, Some(agent));
        let bot = resolve_available_log_bot(self.bot_http.as_deref(), &candidates, channel_id)
            .await
            .inspect_err(|error| {
                tracing::warn!("routine log bot resolution failed for {agent}: {error}")
            })?;
        Ok(Some(RoutineLogTarget::new(channel_id, bot)))
    }

    async fn resolve_or_create_log_thread(
        &self,
        store: &RoutineStore,
        bot_http: &dyn RoutineBotHttpPort,
        subject: &RoutineLogSubject<'_>,
        agent_id: &str,
    ) -> Result<RoutineLogTarget> {
        let routine_id = subject.routine.id.as_str();
        let (choice, route, channels) =
            routine_thread_route(&self.pool, routine_id, agent_id, None).await?;
        let provider = &route.provider;
        let saved_thread_id = store
            .get_routine(routine_id)
            .await
            .map_err(|error| anyhow!("load routine {routine_id} before routine log: {error}"))?
            .and_then(|routine| routine.discord_thread_id);
        if let Some(thread_id) = saved_thread_id.as_deref().and_then(parse_channel_id) {
            match thread_owner_bot(bot_http, &channels, provider, agent_id, thread_id).await {
                Ok(bot) => return Ok(RoutineLogTarget::new(thread_id, bot)),
                Err(unread) => {
                    tracing::warn!(
                        routine_id,
                        thread_id = %thread_id,
                        error = %unread.message,
                        "saved routine discord thread is not reusable; creating replacement"
                    );
                }
            }
        }

        let parent_channel_id =
            log_channel_id(agent_id, &route.channel).map_err(anyhow::Error::msg)?;
        let (thread_id, bot) = create_routine_thread(
            bot_http,
            provider.as_str(),
            agent_id,
            parent_channel_id,
            &routine_thread_title(presentation::public_name(subject.routine), agent_id),
        )
        .await?;
        store
            .update_choice_discord_thread_id(routine_id, &thread_id.to_string(), agent_id, &choice)
            .await
            .map_err(|error| anyhow!("persist routine discord_thread_id failed: {error}"))?;
        Ok(RoutineLogTarget::new(thread_id, bot))
    }

    async fn persist_run_log_status(
        &self,
        store: &RoutineStore,
        run_id: &str,
        status: &RoutineDiscordLogStatus,
    ) {
        if let Err(error) = store
            .record_discord_log_result(run_id, &status.status, status.warning.as_deref())
            .await
        {
            tracing::warn!(
                run_id,
                error = %error,
                "failed to persist routine discord log status"
            );
        }
    }
}

impl From<LogResult> for RoutineDiscordLogStatus {
    fn from(posted: LogResult) -> Self {
        let status = match posted {
            Ok(true) => "ok",
            Ok(false) => "skipped",
            Err(error) => return Self::failed(error),
        };
        Self {
            status: status.to_string(),
            warning_code: None,
            warning: None,
        }
    }
}

impl RoutineDiscordLogStatus {
    fn failed(warning: String) -> Self {
        let warning_code = classify_warning(&warning);
        tracing::warn!(warning, warning_code, "routine discord log failed");
        Self {
            status: "failed".to_string(),
            warning_code: Some(warning_code.to_string()),
            warning: Some(warning),
        }
    }
}

struct RoutineLogTarget {
    target: String,
    bot: String,
}

impl RoutineLogTarget {
    fn new(channel_id: u64, bot: String) -> Self {
        Self {
            target: format!("channel:{channel_id}"),
            bot,
        }
    }
}

async fn load_logged_routine(
    store: &RoutineStore,
    routine_id: &str,
    logging: &str,
) -> Result<RoutineRecord, String> {
    store
        .get_routine(routine_id)
        .await
        .map_err(|error| format!("failed to load routine {routine_id} for discord log: {error}"))?
        .ok_or_else(|| format!("routine {routine_id} not found while logging {logging}"))
}

fn parse_channel_id(value: &str) -> Option<u64> {
    let id = value.trim().parse::<u64>().ok()?;
    (id != 0).then_some(id)
}

fn log_channel_id(agent_id: &str, channel: &str) -> Result<u64, String> {
    crate::config::channel_snowflake(channel).ok_or_else(|| {
        format!("agent {agent_id} primary channel is invalid for routine log: {channel}")
    })
}

async fn create_routine_thread(
    bot_http: &dyn RoutineBotHttpPort,
    provider_name: &str,
    agent_id: &str,
    parent_channel_id: u64,
    title: &str,
) -> Result<(u64, String)> {
    let resolved =
        resolve_routine_thread_http(bot_http, provider_name, agent_id, parent_channel_id).await?;
    let thread = resolved
        .target
        .open_log_thread(parent_channel_id, title)
        .await?;
    Ok((thread, resolved.bot))
}

fn routine_thread_title(routine_name: &str, agent_id: &str) -> String {
    let base = format!(
        "routine {} - {}",
        compact_for_title(routine_name),
        compact_for_title(agent_id)
    );
    base.chars().take(90).collect()
}

fn compact_for_title(value: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 64 {
        collapsed
    } else {
        let mut truncated = collapsed.chars().take(61).collect::<String>();
        truncated.push_str("...");
        truncated
    }
}

fn classify_warning(warning: &str) -> &'static str {
    let lower = warning.to_ascii_lowercase();
    if lower.contains("missing permissions")
        || lower.contains("missing access")
        || lower.contains("permission")
        || lower.contains("forbidden")
        || lower.contains("403")
    {
        "discord_permission_denied"
    } else if lower.contains("archived") {
        "discord_thread_archived"
    } else if (lower.contains("thread") && lower.contains("creat"))
        || lower.contains("create thread")
    {
        "discord_thread_creation_failed"
    } else if lower.contains("primary channel is invalid") {
        "discord_channel_invalid"
    } else if lower.contains("no primary channel") {
        "discord_channel_missing"
    } else if lower.contains("agent ") && lower.contains("not found") {
        "agent_not_found"
    } else if lower.contains("enqueue") || lower.contains("message_outbox") {
        "message_outbox_enqueue_failed"
    } else {
        "discord_log_failed"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineLifecycleEvent {
    Attached,
    Paused,
    Resumed,
    Detached,
}

impl RoutineLifecycleEvent {
    fn reason_code(self) -> &'static str {
        match self {
            Self::Attached => "routine_attached",
            Self::Paused => "routine_paused",
            Self::Resumed => "routine_resumed",
            Self::Detached => "routine_detached",
        }
    }
}

pub(crate) const STALE_PAUSED_REASON_CODE: &str = "routine_paused_stale";

pub(crate) fn stale_paused_session_key(routine_id: &str) -> String {
    format!("routine:{routine_id}:paused_stale")
}

async fn resolve_available_log_bot(
    bot_http: Option<&dyn RoutineBotHttpPort>,
    candidates: &[String],
    channel: u64,
) -> Result<String, String> {
    let Some(bot_http) = bot_http else {
        return candidates
            .first()
            .cloned()
            .ok_or_else(|| "no routine discord log bot candidates".to_string());
    };

    let mut errors = Vec::new();
    for bot in candidates {
        match bot_http.resolve(bot, channel).await {
            Ok(_) => return Ok(bot.clone()),
            Err((status, error)) => errors.push(format!("{bot}: {status} {error}")),
        }
    }

    Err(format!(
        "no routine discord log bot available ({})",
        errors.join("; ")
    ))
}

fn routine_log_bot_candidates(provider_bot: Option<&str>, agent_id: Option<&str>) -> Vec<String> {
    let mut candidates = Vec::new();
    for bot in [provider_bot, agent_id, Some(UtilityBotRole::Notify.alias())]
        .into_iter()
        .flatten()
    {
        let bot = bot.trim();
        if bot.is_empty() || candidates.iter().any(|candidate| candidate == bot) {
            continue;
        }
        candidates.push(bot.to_string());
    }
    candidates
}

fn routine_lifecycle_message(routine: &RoutineRecord, event: RoutineLifecycleEvent) -> String {
    let name = compact(presentation::public_name(routine), 80);
    let summary = match event {
        RoutineLifecycleEvent::Attached
            if routine.last_result.as_deref() == Some(super::builtin_check::WEB_UNREACHABLE) =>
        {
            "만들었어요. 지금은 접속되지 않아요."
        }
        RoutineLifecycleEvent::Attached => "만들었어요.",
        RoutineLifecycleEvent::Resumed => "다시 시작했어요.",
        RoutineLifecycleEvent::Detached => "지웠어요.",
        RoutineLifecycleEvent::Paused
            if routine.pause_reason.as_deref() == Some(super::store::PAUSE_REASON_MANUAL) =>
        {
            "직접 멈췄어요. 따로 하실 일은 없어요."
        }
        RoutineLifecycleEvent::Paused => {
            return presentation::attention_message(routine, "예약 작업이 멈췄어요.");
        }
    };
    format!("‘{name}’ 예약 작업을 {summary}")
}

fn stale_paused_message(routine: &RoutineRecord, paused_for_secs: i64) -> String {
    presentation::attention_message(
        routine,
        &format!("{} 동안 멈춰 있어요.", humanize_secs(paused_for_secs)),
    )
}

fn humanize_secs(secs: i64) -> String {
    let secs = secs.max(0);
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let minutes = (secs % 3_600) / 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 && days == 0 {
        parts.push(format!("{minutes}m"));
    }
    if parts.is_empty() {
        format!("{secs}s")
    } else {
        parts.join(" ")
    }
}
