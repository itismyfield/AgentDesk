use adk_runtime::services::discord_http::{HttpOutbound, discord_api_base_url};
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use std::collections::HashMap;

use crate::domain::outbound::port::DispatchMessagePostError;
use crate::domain::outbound::{
    DeliveryResult, DiscordOutboundPolicy, OutboundDelivery, OutboundIntent, OutboundTargetKey,
    first_raw_message_id,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueAnnouncementDeliveryError {
    detail: String,
    pub http_status: Option<reqwest::StatusCode>,
    pub discord_error_code: Option<i64>,
}

impl IssueAnnouncementDeliveryError {
    fn new(detail: impl Into<String>) -> Self {
        Self {
            detail: detail.into(),
            http_status: None,
            discord_error_code: None,
        }
    }
}

impl From<DispatchMessagePostError> for IssueAnnouncementDeliveryError {
    fn from(error: DispatchMessagePostError) -> Self {
        Self {
            detail: error.to_string(),
            http_status: error.http_status(),
            discord_error_code: error.discord_error_code(),
        }
    }
}

impl std::fmt::Display for IssueAnnouncementDeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for IssueAnnouncementDeliveryError {}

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

#[derive(Clone, Debug)]
pub struct IssueAnnouncementRow {
    pub title: String,
    pub channel_id: String,
    pub message_id: String,
    pub created_at: DateTime<Utc>,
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
    .await
    .map_err(|error| error.to_string())?;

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
    F: FnOnce(&str) -> Vec<i64>,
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

    for issue_number in mainline_scanner(repo) {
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
        Some(token) => send_issue_announcement_message(
            &token,
            &row.channel_id,
            Some(&row.message_id),
            &content,
            &log_key,
            "completed",
        )
        .await
        .map_err(|error| error.to_string()),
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
                 WHERE repo = $1 AND issue_number = $2",
            )
            .bind(&event.repo)
            .bind(event.issue_number)
            .bind(event.kind.as_str())
            .bind(event.pr_number)
            .bind(&event.pr_url)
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
                 WHERE repo = $1 AND issue_number = $2",
            )
            .bind(&event.repo)
            .bind(event.issue_number)
            .bind(&error)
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
    let rows = sqlx::query(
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

    let mut announcements = HashMap::with_capacity(rows.len());
    for row in rows {
        let issue_number: i64 = row
            .try_get("issue_number")
            .map_err(|error| format!("read issue announcement issue_number: {error}"))?;
        announcements.insert(issue_number, parse_issue_announcement_row(&row)?);
    }
    Ok(announcements)
}

async fn resolve_announcement_channel_pg(
    pool: &PgPool,
    requested_channel_id: Option<&str>,
    agent_id: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(channel_id) = requested_channel_id.and_then(trim_non_empty) {
        return Ok(Some(normalize_channel_id(&channel_id)));
    }

    let Some(agent_id) = agent_id.and_then(trim_non_empty) else {
        return Ok(None);
    };
    let Some(channel_id) =
        crate::services::agent_channels::resolve_agent_primary_channel_pg(pool, &agent_id)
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
    let row = sqlx::query(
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
    .map_err(|error| format!("load issue announcement {repo}#{issue_number}: {error}"))?;

    row.as_ref().map(parse_issue_announcement_row).transpose()
}

fn parse_issue_announcement_row(row: &PgRow) -> Result<IssueAnnouncementRow, String> {
    Ok(IssueAnnouncementRow {
        title: row
            .try_get("title")
            .map_err(|error| format!("read issue announcement title: {error}"))?,
        channel_id: row
            .try_get("channel_id")
            .map_err(|error| format!("read issue announcement channel_id: {error}"))?,
        message_id: row
            .try_get("message_id")
            .map_err(|error| format!("read issue announcement message_id: {error}"))?,
        created_at: row
            .try_get("created_at")
            .map_err(|error| format!("read issue announcement created_at: {error}"))?,
    })
}

pub fn render_active_card(
    issue_number: i64,
    title: &str,
    agent_id: Option<&str>,
    created_at: DateTime<Utc>,
) -> String {
    let assignee = agent_id
        .and_then(trim_non_empty)
        .map(|agent_id| format!("agent:{agent_id}"))
        .unwrap_or_else(|| "unassigned".to_string());
    format!(
        "📋 **새 이슈 #{issue_number}** — {title}\n> 상태: 🟡 open\n> 담당: {assignee}\n> 발행: <t:{}:R>",
        created_at.timestamp()
    )
}

pub fn render_completed_card(
    title: &str,
    row: &IssueAnnouncementRow,
    event: &IssueCompletionEvent,
) -> String {
    let completion = match event.kind {
        IssueCompletionKind::Merged => match (event.pr_number, event.pr_url.as_deref()) {
            (Some(number), Some(url)) => format!("머지: PR #{number} {url}"),
            (Some(number), None) => format!("머지: PR #{number}"),
            (None, _) => "머지: PR merged".to_string(),
        },
        IssueCompletionKind::Closed => "종료: issue closed".to_string(),
    };
    format!(
        "✅ **#{} 완료** — {title}\n> {completion}\n> 소요: {}\n> 발행: <t:{}:R>",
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
) -> Result<String, IssueAnnouncementDeliveryError> {
    let client = HttpOutbound::new(
        adk_runtime::services::discord_http::build_discord_reqwest_client(),
        token.to_string(),
        discord_api_base_url(),
    );
    let channel_id = channel_id.trim();
    let channel_id_num = channel_id.parse::<u64>().map_err(|error| {
        IssueAnnouncementDeliveryError::new(format!(
            "invalid issue announcement channel id {channel_id}: {error}"
        ))
    })?;
    if let Some(message_id) = edit_message_id {
        let message_id = message_id.trim();
        message_id.parse::<u64>().map_err(|error| {
            IssueAnnouncementDeliveryError::new(format!(
                "invalid issue announcement edit message id {message_id}: {error}"
            ))
        })?;
        return client
            .edit_message(channel_id, message_id, content)
            .await
            .map_err(IssueAnnouncementDeliveryError::from);
    }

    let message = OutboundIntent::new(
        correlation_id.to_string(),
        event_id.to_string(),
        content.to_string(),
        OutboundTargetKey::channel(channel_id_num),
        DiscordOutboundPolicy::review_notification(),
    );
    match client.deliver(message).await {
        DeliveryResult::Sent { messages, .. } | DeliveryResult::Fallback { messages, .. } => {
            first_raw_message_id(&messages).ok_or_else(|| {
                IssueAnnouncementDeliveryError::new(
                    "issue announcement delivery returned no message id",
                )
            })
        }
        DeliveryResult::Duplicate {
            existing_messages, ..
        } => first_raw_message_id(&existing_messages).ok_or_else(|| {
            IssueAnnouncementDeliveryError::new("duplicate issue announcement without message id")
        }),
        DeliveryResult::Skip { .. } => Err(IssueAnnouncementDeliveryError::new(
            "issue announcement delivery skipped",
        )),
        DeliveryResult::TransientFailure { reason }
        | DeliveryResult::PermanentFailure { reason }
        | DeliveryResult::ConfirmedMissing { reason } => {
            Err(IssueAnnouncementDeliveryError::new(reason))
        }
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

fn trim_non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}
