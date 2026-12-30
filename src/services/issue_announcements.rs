use adk_runtime::services::discord_http::{HttpOutbound, discord_api_base_url};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::collections::HashMap;

use crate::domain::outbound::{
    DeliveryResult, DiscordOutboundPolicy, OutboundDelivery, OutboundIntent, OutboundTargetKey,
    first_raw_message_id,
};

#[derive(Clone, Debug)]
pub struct IssueAnnouncementCreate {
    pub repo: String,
    pub issue_number: i64,
    pub issue_url: String,
    pub title: String,
    pub agent_id: Option<String>,
    pub announcement_channel_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueAnnouncementCreated {
    pub channel_id: String,
    pub message_id: String,
}

enum_labels!(
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum IssueCompletionKind {
        Closed => "closed",
        Merged => "merged",
    }
    fn as_str(&self) -> &'static str
);

#[derive(Clone, Debug)]
pub struct IssueCompletionEvent {
    pub repo: String,
    pub issue_number: i64,
    pub title: Option<String>,
    pub kind: IssueCompletionKind,
    pub pr_number: Option<i64>,
    pub pr_url: Option<String>,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct IssueAnnouncementRow {
    pub title: String,
    pub channel_id: String,
    pub message_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct OpenAnnouncementRow {
    issue_number: i64,
    #[sqlx(flatten)]
    row: IssueAnnouncementRow,
}

pub async fn create_issue_announcement_pg(
    pool: &PgPool,
    input: IssueAnnouncementCreate,
) -> Result<Option<IssueAnnouncementCreated>, String> {
    let Some(channel_id) = resolve_announcement_channel_pg(
        pool,
        input.announcement_channel_id.as_deref(),
        input.agent_id.as_deref(),
    )
    .await?
    else {
        return Ok(None);
    };

    let token =
        crate::credential::read_bot_token(crate::domain::bot_role::UtilityBotRole::Notify.alias())
            .ok_or_else(|| "no notify bot token configured".to_string())?;
    let created_at = Utc::now();
    let content = render_active_card(
        input.issue_number,
        &input.title,
        input.agent_id.as_deref(),
        created_at,
    );
    let message_id = send_issue_announcement_message(
        &token,
        &channel_id,
        None,
        &content,
        &format!("issue_announcement:{}:{}", input.repo, input.issue_number),
        "created",
    )
    .await?;

    sqlx::query(
        "INSERT INTO issue_announcements (
            repo, issue_number, issue_url, title, agent_id,
            channel_id, message_id, created_at, updated_at
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())
         ON CONFLICT (repo, issue_number) DO UPDATE
         SET issue_url = EXCLUDED.issue_url,
             title = EXCLUDED.title,
             agent_id = EXCLUDED.agent_id,
             channel_id = EXCLUDED.channel_id,
             message_id = EXCLUDED.message_id,
             last_edit_error = NULL,
             invalid_at = NULL,
             updated_at = NOW()",
    )
    .bind(&input.repo)
    .bind(input.issue_number)
    .bind(&input.issue_url)
    .bind(&input.title)
    .bind(&input.agent_id)
    .bind(&channel_id)
    .bind(&message_id)
    .bind(created_at)
    .execute(pool)
    .await
    .map_err(|error| {
        format!(
            "persist issue announcement {}#{}: {error}",
            input.repo, input.issue_number
        )
    })?;

    Ok(Some(IssueAnnouncementCreated {
        channel_id,
        message_id,
    }))
}

pub async fn complete_issue_announcement_pg(
    pool: &PgPool,
    event: IssueCompletionEvent,
) -> Result<bool, String> {
    let Some(row) = load_open_announcement_pg(pool, &event.repo, event.issue_number).await? else {
        return Ok(false);
    };

    complete_loaded_issue_announcement_pg(pool, &row, &event).await?;
    Ok(true)
}

pub(crate) async fn complete_open_issue_announcements_pg<C, F>(
    pool: &PgPool,
    repo: &str,
    closed_events: C,
    mainline_scanner: F,
) where
    C: FnOnce() -> Vec<IssueCompletionEvent>,
    F: FnOnce(&str) -> Vec<i64> + Send + 'static,
{
    let mut open_announcements = match load_open_announcements_for_repo_pg(pool, repo).await {
        Ok(announcements) => announcements,
        Err(error) => {
            tracing::warn!(
                "[github-sync] {repo}: failed to load open issue announcements: {error}"
            );
            return;
        }
    };

    if open_announcements.is_empty() {
        return;
    }

    for event in closed_events() {
        let Some(row) = open_announcements.remove(&event.issue_number) else {
            continue;
        };
        if let Err(error) = complete_loaded_issue_announcement_pg(pool, &row, &event).await {
            tracing::warn!(
                "[github-sync] {repo}#{}: issue announcement completion edit failed: {error}",
                event.issue_number
            );
        }
    }

    if open_announcements.is_empty() {
        return;
    }

    let target = repo.to_owned();
    let numbers = match tokio::task::spawn_blocking(move || mainline_scanner(&target)).await {
        Ok(numbers) => numbers,
        Err(error) => {
            tracing::warn!("[github-sync] {repo}: mainline scan task failed: {error}");
            return;
        }
    };
    for issue_number in numbers {
        let Some(row) = open_announcements.remove(&issue_number) else {
            continue;
        };
        let event = IssueCompletionEvent {
            repo: repo.to_string(),
            issue_number,
            title: None,
            kind: IssueCompletionKind::Merged,
            pr_number: None,
            pr_url: None,
        };
        if let Err(error) = complete_loaded_issue_announcement_pg(pool, &row, &event).await {
            tracing::warn!(
                "[github-sync] {repo}#{issue_number}: mainline issue announcement completion edit failed: {error}"
            );
        }
        if open_announcements.is_empty() {
            break;
        }
    }
}

async fn complete_loaded_issue_announcement_pg(
    pool: &PgPool,
    row: &IssueAnnouncementRow,
    event: &IssueCompletionEvent,
) -> Result<(), String> {
    let title = event.title.as_deref().unwrap_or(&row.title);
    let content = render_completed_card(title, row, event);
    let log_key = format!("issue_announcement:{}:{}", event.repo, event.issue_number);
    let edit_result = match crate::credential::read_bot_token(
        crate::domain::bot_role::UtilityBotRole::Notify.alias(),
    ) {
        Some(token) => {
            send_issue_announcement_message(
                &token,
                &row.channel_id,
                Some(&row.message_id),
                &content,
                &log_key,
                "completed",
            )
            .await
        }
        None => Err("no notify bot token configured".to_string()),
    };

    match edit_result {
        Ok(_) => {
            sqlx::query(
                "UPDATE issue_announcements
                 SET completed_at = NOW(),
                     completion_kind = $3,
                     completion_pr_number = $4,
                     completion_pr_url = $5,
                     last_edit_error = NULL,
                     updated_at = NOW()
                 WHERE repo = $1 AND issue_number = $2
                   AND channel_id = $6 AND message_id = $7 AND created_at = $8
                   AND completed_at IS NULL AND invalid_at IS NULL",
            )
            .bind(&event.repo)
            .bind(event.issue_number)
            .bind(event.kind.as_str())
            .bind(event.pr_number)
            .bind(&event.pr_url)
            .bind(&row.channel_id)
            .bind(&row.message_id)
            .bind(row.created_at)
            .execute(pool)
            .await
            .map_err(|error| {
                format!(
                    "mark issue announcement completed {}#{}: {error}",
                    event.repo, event.issue_number
                )
            })?;
            Ok(())
        }
        Err(error) => {
            sqlx::query(
                "UPDATE issue_announcements
                 SET last_edit_error = $3,
                     invalid_at = CASE
                         WHEN $3 ILIKE '%404%' OR $3 ILIKE '%unknown message%' THEN NOW()
                         ELSE invalid_at
                     END,
                     updated_at = NOW()
                 WHERE repo = $1 AND issue_number = $2
                   AND channel_id = $4 AND message_id = $5 AND created_at = $6
                   AND completed_at IS NULL AND invalid_at IS NULL",
            )
            .bind(&event.repo)
            .bind(event.issue_number)
            .bind(&error)
            .bind(&row.channel_id)
            .bind(&row.message_id)
            .bind(row.created_at)
            .execute(pool)
            .await
            .map_err(|update_error| {
                format!(
                    "record issue announcement edit failure {}#{}: {update_error}",
                    event.repo, event.issue_number
                )
            })?;
            Err(error)
        }
    }
}

async fn load_open_announcements_for_repo_pg(
    pool: &PgPool,
    repo: &str,
) -> Result<HashMap<i64, IssueAnnouncementRow>, String> {
    let rows: Vec<OpenAnnouncementRow> = sqlx::query_as(
        "SELECT issue_number, title, channel_id, message_id, created_at
         FROM issue_announcements
         WHERE repo = $1
           AND completed_at IS NULL
           AND invalid_at IS NULL
         ORDER BY issue_number ASC",
    )
    .bind(repo)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("load open issue announcements for {repo}: {error}"))?;
    Ok(rows
        .into_iter()
        .map(|open| (open.issue_number, open.row))
        .collect())
}

async fn resolve_announcement_channel_pg(
    pool: &PgPool,
    requested_channel_id: Option<&str>,
    agent_id: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(channel_id) = requested_channel_id.and_then(trim_non_empty) {
        return Ok(Some(normalize_channel_id(channel_id)));
    }

    let Some(agent_id) = agent_id.and_then(trim_non_empty) else {
        return Ok(None);
    };
    let Some(channel_id) =
        crate::services::agent_channels::resolve_agent_primary_channel_pg(pool, agent_id)
            .await
            .map_err(|error| format!("resolve announcement channel for {agent_id}: {error}"))?
    else {
        return Ok(None);
    };
    Ok(Some(normalize_channel_id(&channel_id)))
}

async fn load_open_announcement_pg(
    pool: &PgPool,
    repo: &str,
    issue_number: i64,
) -> Result<Option<IssueAnnouncementRow>, String> {
    sqlx::query_as(
        "SELECT title, channel_id, message_id, created_at
         FROM issue_announcements
         WHERE repo = $1
           AND issue_number = $2
           AND completed_at IS NULL
           AND invalid_at IS NULL
         ORDER BY id DESC
         LIMIT 1",
    )
    .bind(repo)
    .bind(issue_number)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load issue announcement {repo}#{issue_number}: {error}"))
}

pub fn render_active_card(
    issue_number: i64,
    title: &str,
    agent_id: Option<&str>,
    created_at: DateTime<Utc>,
) -> String {
    let title = crate::domain::outbound::intent::notice_links(title, false);
    let assignee = agent_id
        .and_then(trim_non_empty)
        .map(|agent_id| agent_id.to_owned())
        .unwrap_or_else(|| "미정".to_string());
    format!(
        "일감 #{issue_number} ‘{title}’을 등록했어요.\n담당은 {assignee} · <t:{}:R>\n따로 하실 일은 없어요.",
        created_at.timestamp()
    )
}

pub fn render_completed_card(
    title: &str,
    row: &IssueAnnouncementRow,
    event: &IssueCompletionEvent,
) -> String {
    let title = crate::domain::outbound::intent::notice_links(title, false);
    let completion = match event.kind {
        IssueCompletionKind::Merged => match (event.pr_number, event.pr_url.as_deref()) {
            (Some(number), Some(url)) => format!("변경 사항을 반영했어요. PR #{number} <{url}>"),
            (Some(number), None) => format!("변경 사항을 반영했어요. PR #{number}"),
            (None, _) => "변경 사항을 반영했어요.".to_string(),
        },
        IssueCompletionKind::Closed => "일감을 닫았어요.".to_string(),
    };
    format!(
        "일감 #{} ‘{title}’을 마쳤어요. {completion}\n걸린 시간 {} · 등록 <t:{}:R>\n따로 하실 일은 없어요.",
        event.issue_number,
        format_elapsed(Utc::now().signed_duration_since(row.created_at)),
        row.created_at.timestamp()
    )
}

fn format_elapsed(duration: chrono::Duration) -> String {
    let seconds = duration.num_seconds().max(0);
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

pub async fn send_issue_announcement_message(
    token: &str,
    channel_id: &str,
    edit_message_id: Option<&str>,
    content: &str,
    correlation_id: &str,
    event_id: &str,
) -> Result<String, String> {
    let client = HttpOutbound::new(
        adk_runtime::services::discord_http::build_discord_reqwest_client(),
        token.to_string(),
        discord_api_base_url(),
    );
    let channel_id = channel_id.trim();
    let channel_id_num = channel_id
        .parse::<u64>()
        .map_err(|error| format!("invalid issue announcement channel id {channel_id}: {error}"))?;
    let content = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(content);
    let mut message = OutboundIntent::new(
        correlation_id,
        event_id,
        content,
        OutboundTargetKey::channel(channel_id_num),
        DiscordOutboundPolicy::review_notification(),
    );
    if let Some(message_id) = edit_message_id {
        let message_id = crate::domain::outbound::result::parse_message_id(message_id.trim())?;
        message.operation = crate::domain::outbound::OutboundOperationKey::Edit { message_id };
        message.policy = DiscordOutboundPolicy::preserve_inline_content().without_idempotency();
    }
    match client
        .deliver(message.notice(if edit_message_id.is_some() {
            "일감 완료"
        } else {
            "새 일감"
        }))
        .await
    {
        DeliveryResult::Sent { messages, .. }
        | DeliveryResult::Fallback { messages, .. }
        | DeliveryResult::Duplicate {
            existing_messages: messages,
            ..
        } => first_raw_message_id(&messages)
            .ok_or_else(|| "issue announcement delivery returned no message id".to_string()),
        DeliveryResult::Skip { reason }
        | DeliveryResult::TransientFailure { reason, .. }
        | DeliveryResult::PermanentFailure { reason, .. }
        | DeliveryResult::ConfirmedMissing { reason } => Err(reason),
    }
}

fn normalize_channel_id(channel_id: &str) -> String {
    let trimmed = channel_id.trim();
    if trimmed.parse::<u64>().is_ok() {
        return trimmed.to_string();
    }
    crate::config::resolve_channel_alias(trimmed)
        .map(|value| value.to_string())
        .unwrap_or_else(|| trimmed.to_string())
}

fn trim_non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}
