use adk_runtime::services::discord_http::admitted;
use anyhow::{Result, anyhow};
use poise::serenity_prelude::ChannelId;
use serde::Serialize;
use sqlx::PgPool;
use std::sync::Arc;

use crate::domain::bot_role::UtilityBotRole;

use super::discord_port::{RoutineBotHttpPort, resolve_routine_thread_http};
use super::execution_mode::{AttentionTarget, attention_target};
use super::provider_choice::{AgentProviderChannels, routine_thread_route};
use super::run_diagnostics::formatting::*;
use super::runtime::RoutineRunOutcome;
use super::store::{RoutineRecord, RoutineStore};
use super::text::compact;

#[cfg(any(test, feature = "test-support"))]
#[path = "discord_log/test_support.rs"]
pub mod bot_http_tests;
mod failure_alert;
mod presentation;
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
    routine_id: &'a str,
    routine_name: &'a str,
    agent_id: Option<&'a str>,
    thread_id: Option<&'a str>,
}

impl<'a> RoutineLogSubject<'a> {
    fn new(
        store: &'a RoutineStore,
        routine: &'a RoutineRecord,
        attention: AttentionTarget,
    ) -> Self {
        let thread = attention == AttentionTarget::Thread;
        Self {
            store: thread.then_some(store),
            attention,
            routine_id: &routine.id,
            routine_name: &routine.name,
            agent_id: routine.agent_id.as_deref(),
            thread_id: thread
                .then_some(routine.discord_thread_id.as_deref())
                .flatten(),
        }
    }
}

#[derive(Clone)]
pub struct RoutineDiscordLogger {
    pool: Arc<PgPool>,
    bot_http: Option<Arc<dyn RoutineBotHttpPort>>,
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
        Self { pool, bot_http }
    }

    pub async fn log_routine_event_by_id(
        &self,
        store: &RoutineStore,
        routine_id: &str,
        event: RoutineLifecycleEvent,
    ) -> RoutineDiscordLogStatus {
        self.post_routine_event(store, routine_id, event)
            .await
            .into()
    }

    async fn post_routine_event(
        &self,
        store: &RoutineStore,
        routine_id: &str,
        event: RoutineLifecycleEvent,
    ) -> LogResult {
        let reason_code = event.reason_code();
        let routine = load_logged_routine(store, routine_id, reason_code).await?;
        let attention = self.routine_attention_target(store, &routine).await?;
        if attention == AttentionTarget::None
            || attention == AttentionTarget::Channel && event != RoutineLifecycleEvent::Paused
        {
            return Ok(false);
        }
        self.log_to_routine_target(
            RoutineLogSubject::new(store, &routine, attention),
            reason_code,
            &format!("routine:{routine_id}:{reason_code}"),
            &routine_lifecycle_message(&routine, event),
            LogDedupe::Standard,
        )
        .await
    }

    pub async fn log_run_outcome(
        &self,
        store: &RoutineStore,
        outcome: &RoutineRunOutcome,
    ) -> RoutineDiscordLogStatus {
        let posted = self.log_public_run_outcome(store, outcome).await;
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
        self.post_stale_paused(store, routine, paused_for_secs, dedupe_ttl_secs)
            .await
            .into()
    }

    async fn post_stale_paused(
        &self,
        store: &RoutineStore,
        routine: &RoutineRecord,
        paused_for_secs: i64,
        dedupe_ttl_secs: i64,
    ) -> LogResult {
        let attention = self.routine_attention_target(store, routine).await?;
        if attention == AttentionTarget::None {
            return Ok(false);
        }
        let subject = RoutineLogSubject::new(store, routine, attention);
        if attention == AttentionTarget::Thread
            && subject.thread_id.and_then(parse_channel_id).is_none()
        {
            tracing::warn!(
                routine_id = %routine.id,
                routine = %routine.name,
                paused_for_secs,
                "routine paused stall has no discord thread; logging instead of alerting"
            );
            return Ok(false);
        }
        self.log_to_routine_target(
            subject,
            STALE_PAUSED_REASON_CODE,
            &stale_paused_session_key(&routine.id),
            &stale_paused_message(routine, paused_for_secs),
            LogDedupe::AlertTtl(dedupe_ttl_secs),
        )
        .await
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
        let message = OutboxMessage {
            target: &target.target,
            content,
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
        let agent_id = subject
            .agent_id
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(thread_id) = subject.thread_id.and_then(parse_channel_id) {
            let bot = match agent_id {
                Some(agent_id) => self
                    .routine_thread_bot(subject.routine_id, agent_id)
                    .await
                    .inspect_err(|error| {
                        tracing::warn!(
                            "routine thread log bot resolution failed for {agent_id}: {error}"
                        )
                    })?,
                None => UtilityBotRole::Notify.alias().to_string(),
            };
            return Ok(Some(RoutineLogTarget::new(thread_id, bot)));
        }
        let Some(agent_id) = agent_id else {
            return Ok(None);
        };
        if let (Some(store), Some(bot_http)) = (subject.store, self.bot_http.as_deref()) {
            match self
                .resolve_or_create_log_thread(store, bot_http, subject, agent_id)
                .await
            {
                Ok(target) => return Ok(Some(target)),
                Err(error) => {
                    tracing::warn!(
                        routine_id = subject.routine_id,
                        agent_id,
                        error = %error,
                        "routine discord thread setup failed; falling back to agent primary channel"
                    );
                }
            }
        }
        self.resolve_primary_log_target(subject, agent_id)
            .await
            .map(Some)
    }

    async fn resolve_primary_log_target(
        &self,
        subject: &RoutineLogSubject<'_>,
        agent_id: &str,
    ) -> Result<RoutineLogTarget, String> {
        let (channel, provider) = if subject.attention == AttentionTarget::Channel {
            let (_, route, _) = routine_thread_route(&self.pool, subject.routine_id, agent_id)
                .await
                .map_err(|e| e.to_string())?;
            (route.channel, Some(route.provider))
        } else {
            let bindings = crate::db::agents::load_agent_channel_bindings_pg(&self.pool, agent_id)
                .await
                .map_err(|error| {
                    format!("load agent bindings for routine log {agent_id}: {error}")
                })?
                .ok_or_else(|| format!("agent {agent_id} not found for routine log"))?;
            let primary_channel = bindings.primary_channel().ok_or_else(|| {
                format!("agent {agent_id} has no primary channel for routine log")
            })?;
            (primary_channel, bindings.resolved_primary_provider_kind())
        };
        let channel_id = log_channel_id(agent_id, &channel)?;
        if provider.is_none() {
            tracing::warn!(
                "agent {agent_id} has no primary provider for routine log; trying fallback bots"
            );
        }
        let provider = provider.as_ref().map(|provider| provider.as_str());
        let candidates = routine_log_bot_candidates(provider, Some(agent_id));
        let bot = resolve_available_log_bot(self.bot_http.as_deref(), &candidates)
            .await
            .inspect_err(|error| {
                tracing::warn!("routine log bot resolution failed for {agent_id}: {error}")
            })?;
        Ok(RoutineLogTarget::new(channel_id, bot))
    }

    async fn resolve_or_create_log_thread(
        &self,
        store: &RoutineStore,
        bot_http: &dyn RoutineBotHttpPort,
        subject: &RoutineLogSubject<'_>,
        agent_id: &str,
    ) -> Result<RoutineLogTarget> {
        let routine_id = subject.routine_id;
        let (choice, route, channels) =
            routine_thread_route(&self.pool, routine_id, agent_id).await?;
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
            &routine_thread_title(subject.routine_name, agent_id),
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
    fn new(channel_id: ChannelId, bot: String) -> Self {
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

async fn run_attention_target(
    store: &RoutineStore,
    run_id: &str,
) -> Result<AttentionTarget, String> {
    let mode = store.run_execution_mode(run_id).await;
    mode.map(|mode| attention_target(mode.as_deref()))
        .map_err(|error| error.to_string())
}

fn parse_channel_id(value: &str) -> Option<ChannelId> {
    let id = value.trim().parse::<u64>().ok()?;
    (id != 0).then(|| ChannelId::new(id))
}

fn log_channel_id(agent_id: &str, channel: &str) -> Result<ChannelId, String> {
    crate::config::channel_snowflake(channel)
        .map(ChannelId::new)
        .ok_or_else(|| {
            format!("agent {agent_id} primary channel is invalid for routine log: {channel}")
        })
}

async fn create_routine_thread(
    bot_http: &dyn RoutineBotHttpPort,
    provider_name: &str,
    agent_id: &str,
    parent_channel_id: ChannelId,
    title: &str,
) -> Result<(ChannelId, String)> {
    let resolved = resolve_routine_thread_http(bot_http, provider_name, agent_id).await?;
    let new = poise::serenity_prelude::builder::CreateThread::new(title)
        .kind(poise::serenity_prelude::ChannelType::PublicThread)
        .auto_archive_duration(poise::serenity_prelude::AutoArchiveDuration::OneDay);
    let thread = admitted(parent_channel_id.create_thread(&*resolved.http, new))
        .await
        .map_err(|error| {
            anyhow!(
                "discord create thread in {}: {error}",
                parent_channel_id.get()
            )
        })?;
    if thread.parent_id == Some(parent_channel_id)
        && thread.kind == poise::serenity_prelude::ChannelType::PublicThread
        && thread.id != parent_channel_id
    {
        crate::services::channel_roles::config_projection::remember_thread_parent(
            thread.id,
            parent_channel_id,
        );
    }
    Ok((thread.id, resolved.bot))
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

    fn label(self) -> &'static str {
        self.reason_code().trim_start_matches("routine_")
    }
}

pub(crate) const STALE_PAUSED_REASON_CODE: &str = "routine_paused_stale";

pub(crate) fn stale_paused_session_key(routine_id: &str) -> String {
    format!("routine:{routine_id}:paused_stale")
}

async fn resolve_available_log_bot(
    bot_http: Option<&dyn RoutineBotHttpPort>,
    candidates: &[String],
) -> Result<String, String> {
    let Some(bot_http) = bot_http else {
        return candidates
            .first()
            .cloned()
            .ok_or_else(|| "no routine discord log bot candidates".to_string());
    };

    let mut errors = Vec::new();
    for bot in candidates {
        match bot_http.resolve(bot).await {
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
    routine_log_block_message(
        &format!("루틴 {}", event.label()),
        vec![(
            "기본",
            vec![
                field_line("routine", &compact(&routine.name, 80)),
                field_line("id", short_id(&routine.id)),
                field_line(
                    "script",
                    &script_ref_for_message(routine.script_ref.as_deref().unwrap_or("-"), 120),
                ),
                field_line("status", &routine.status),
            ],
        )],
    )
}

fn stale_paused_message(routine: &RoutineRecord, paused_for_secs: i64) -> String {
    presentation::attention_message(
        routine,
        &format!(
            "일시정지가 {} 지속됨 · 수동 resume 또는 점검이 필요합니다",
            humanize_secs(paused_for_secs)
        ),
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    #[test]
    fn run_outcome_message_redacts_secret_but_keeps_diagnostic_class() {
        let routine = RoutineRecord {
            description: None,
            is_test: false,
            id: "routine-123456789".to_string(),
            agent_id: None,
            fallback_agent_id: None,
            max_retries: 0,
            script_ref: Some("secret.js".to_string()),
            name: "Secret Routine".to_string(),
            status: "enabled".to_string(),
            execution_strategy: "fresh".to_string(),
            schedule: None,
            next_due_at: None,
            last_run_at: None,
            last_result: None,
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: None,
            in_flight_run_id: None,
            pause_reason: None,
            post_prompt: true,
            source_message_url: None,
            wake_on_check: false,
            one_shot: false,
            expires_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let diagnostic = "routine script secret.js tick(ctx) failed: api_key=sk-live-secret";
        let outcome = RoutineRunOutcome {
            run_id: "run-123456789".to_string(),
            routine_id: routine.id.clone(),
            script_ref: routine.script_ref.clone().unwrap(),
            action: "error".to_string(),
            status: "failed".to_string(),
            result_json: Some(json!({
                "error": crate::services::routines::loader::ROUTINE_TICK_ERROR_PUBLIC_REASON,
                "diagnostic_class": crate::services::routines::loader::ROUTINE_TICK_ERROR_PUBLIC_REASON,
            })),
            error: Some(
                crate::services::routines::loader::ROUTINE_TICK_ERROR_PUBLIC_REASON.to_string(),
            ),
        };

        let message = run_outcome_section(&routine, &outcome, None);
        let api_json = serde_json::to_string(&outcome).unwrap();
        assert!(message.contains("routine_tick_exception"), "{message}");
        assert!(api_json.contains("routine_tick_exception"), "{api_json}");
        assert!(!message.contains("sk-live-secret"), "{message}");
        assert!(!api_json.contains("sk-live-secret"), "{api_json}");
        assert!(!message.contains(diagnostic), "{message}");
        assert!(!api_json.contains(diagnostic), "{api_json}");
        assert!(
            serde_json::to_value(&outcome)
                .unwrap()
                .get("fresh_context_guaranteed")
                .is_none()
        );
    }

    #[test]
    fn routine_log_bot_candidates_dedupes_and_keeps_notify_fallback() {
        assert_eq!(
            routine_log_bot_candidates(Some("codex"), Some("maker")),
            vec!["codex", "maker", "notify"]
        );
        assert_eq!(
            routine_log_bot_candidates(Some(" maker "), Some("maker")),
            vec!["maker", "notify"]
        );
        assert_eq!(routine_log_bot_candidates(None, Some("")), vec!["notify"]);
    }
}
