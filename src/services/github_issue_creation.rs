use serde::Serialize;
use sqlx::PgPool;

use crate::github::{self, CreatedIssue, issue_format::PreparedIssue};
use crate::services::issue_announcements::{
    IssueAnnouncementCreate, IssueAnnouncementCreated, IssueCompletionEvent, IssueCompletionKind,
    complete_issue_announcement_pg, create_issue_announcement_pg,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCreationMode {
    Standard,
    GithubOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubIssueCreateRequest {
    pub origin: String,
    pub mode: IssueCreationMode,
    pub repo: String,
    issue: PreparedIssue,
    pub announcement: IssueAnnouncementSync,
}

impl GitHubIssueCreateRequest {
    pub fn new(origin: impl Into<String>, repo: impl Into<String>, issue: PreparedIssue) -> Self {
        Self {
            origin: origin.into(),
            mode: IssueCreationMode::Standard,
            repo: repo.into(),
            issue,
            announcement: IssueAnnouncementSync::disabled("announcement sync not configured"),
        }
    }

    pub fn github_only(
        origin: impl Into<String>,
        repo: impl Into<String>,
        issue: PreparedIssue,
        reason: impl Into<String>,
    ) -> Self {
        let reason = reason.into();
        Self {
            origin: origin.into(),
            mode: IssueCreationMode::GithubOnly,
            repo: repo.into(),
            issue,
            announcement: IssueAnnouncementSync::disabled(reason),
        }
    }

    pub fn with_announcement(mut self, announcement: IssueAnnouncementSync) -> Self {
        self.announcement = announcement;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueAnnouncementSync {
    Enabled(IssueAnnouncementSyncOptions),
    Disabled { reason: String },
}

impl IssueAnnouncementSync {
    pub fn enabled(options: IssueAnnouncementSyncOptions) -> Self {
        Self::Enabled(options)
    }

    pub fn disabled(reason: impl Into<String>) -> Self {
        Self::Disabled {
            reason: reason.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueAnnouncementSyncOptions {
    pub agent_id: Option<String>,
    pub announcement_channel_id: Option<String>,
    pub complete_if_closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IssueAnnouncementSyncOutcome {
    pub enabled: bool,
    pub channel_id: Option<String>,
    pub message_id: Option<String>,
    pub error: Option<String>,
    pub skipped_reason: Option<String>,
}

impl IssueAnnouncementSyncOutcome {
    fn synced(created: IssueAnnouncementCreated) -> Self {
        Self {
            enabled: true,
            channel_id: Some(created.channel_id),
            message_id: Some(created.message_id),
            error: None,
            skipped_reason: None,
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            enabled: true,
            channel_id: None,
            message_id: None,
            error: Some(error.into()),
            skipped_reason: None,
        }
    }

    fn skipped(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            channel_id: None,
            message_id: None,
            error: None,
            skipped_reason: Some(reason.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitHubIssueCreationResult {
    pub origin: String,
    pub mode: IssueCreationMode,
    pub issue: CreatedIssue,
    pub applied_labels: Vec<String>,
    pub announcement: IssueAnnouncementSyncOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueCreationError {
    GhUnavailable,
    GitHub(String),
}

impl std::fmt::Display for IssueCreationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::GhUnavailable => f.write_str("gh CLI is not available on this system"),
            Self::GitHub(error) => write!(f, "gh issue create failed: {error}"),
        }
    }
}

impl std::error::Error for IssueCreationError {}

pub async fn create_github_issue_with_side_effects(
    pool: Option<&PgPool>,
    request: GitHubIssueCreateRequest,
) -> Result<GitHubIssueCreationResult, IssueCreationError> {
    if !github::gh_available().await {
        return Err(IssueCreationError::GhUnavailable);
    }
    let issue = github::create_issue(&request.repo, &request.issue)
        .await
        .map_err(IssueCreationError::GitHub)?;
    Ok(finish_creation(pool, request, issue).await)
}

async fn finish_creation(
    pool: Option<&PgPool>,
    request: GitHubIssueCreateRequest,
    issue: CreatedIssue,
) -> GitHubIssueCreationResult {
    let announcement = sync_issue_announcement(pool, &request, &issue).await;

    GitHubIssueCreationResult {
        origin: request.origin,
        mode: request.mode,
        issue,
        applied_labels: request.issue.labels().to_vec(),
        announcement,
    }
}

async fn sync_issue_announcement(
    pool: Option<&PgPool>,
    request: &GitHubIssueCreateRequest,
    issue: &CreatedIssue,
) -> IssueAnnouncementSyncOutcome {
    let options = match &request.announcement {
        IssueAnnouncementSync::Enabled(options) => options,
        IssueAnnouncementSync::Disabled { reason } => {
            tracing::info!(
                "[issues] created GitHub-only issue {}#{} from {}: announcement sync disabled: {}",
                request.repo,
                issue.number,
                request.origin,
                reason
            );
            return IssueAnnouncementSyncOutcome::skipped(reason.clone());
        }
    };

    let agent_id = trim_non_empty(options.agent_id.as_deref());
    let announcement_channel_id = trim_non_empty(options.announcement_channel_id.as_deref());
    let Some(pool) = pool else {
        if agent_id.is_some() || announcement_channel_id.is_some() {
            return IssueAnnouncementSyncOutcome::failed(
                "postgres pool unavailable for issue announcement",
            );
        }
        return IssueAnnouncementSyncOutcome::skipped("no announcement target configured");
    };

    match create_issue_announcement_pg(
        pool,
        IssueAnnouncementCreate {
            repo: request.repo.clone(),
            issue_number: issue.number,
            issue_url: issue.url.clone(),
            title: request.issue.title().to_owned(),
            agent_id,
            announcement_channel_id,
        },
    )
    .await
    {
        Ok(Some(announcement)) => {
            if options.complete_if_closed
                && matches!(
                    github::issue_state(&request.repo, issue.number)
                        .await
                        .as_deref(),
                    Ok("CLOSED")
                )
            {
                if let Err(error) = complete_issue_announcement_pg(
                    pool,
                    IssueCompletionEvent {
                        repo: request.repo.clone(),
                        issue_number: issue.number,
                        title: Some(request.issue.title().to_owned()),
                        kind: IssueCompletionKind::Closed,
                        pr_number: None,
                        pr_url: None,
                    },
                )
                .await
                {
                    tracing::warn!(
                        "[issues] immediate completion announcement edit failed for {}#{}: {}",
                        request.repo,
                        issue.number,
                        error
                    );
                }
            }
            IssueAnnouncementSyncOutcome::synced(announcement)
        }
        Ok(None) => IssueAnnouncementSyncOutcome::skipped("no announcement channel resolved"),
        Err(error) => {
            tracing::warn!(
                "[issues] created GitHub issue {}#{} but failed to announce: {}",
                request.repo,
                issue.number,
                error
            );
            IssueAnnouncementSyncOutcome::failed(error)
        }
    }
}

pub async fn resolve_known_agent_id_pg(
    pool: &PgPool,
    agent_id: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(agent_id) = trim_non_empty(agent_id) else {
        return Ok(None);
    };

    let exists = sqlx::query_scalar::<_, String>("SELECT id FROM agents WHERE id = $1 LIMIT 1")
        .bind(&agent_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("resolve agent {agent_id}: {error}"))?;

    if exists.is_none() {
        tracing::warn!("[issues] unknown agent '{agent_id}'");
    }

    Ok(exists)
}

fn trim_non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(labels: Vec<String>) -> PreparedIssue {
        github::issue_format::IssueDraft {
            title: "Centralize issue creation".into(),
            background: "Background".into(),
            content: vec!["Create an issue".into()],
            dod: vec!["It works".into()],
            labels,
            ..Default::default()
        }
        .prepare()
        .unwrap()
    }

    fn created() -> CreatedIssue {
        CreatedIssue {
            number: 3742,
            url: "https://github.com/itismyfield/AgentDesk/issues/3742".into(),
        }
    }

    #[tokio::test]
    async fn standard_creation_reports_enabled_sync_outcomes_without_live_github() {
        let request = GitHubIssueCreateRequest::new(
            "api_github_issues_create",
            "itismyfield/AgentDesk",
            prepared(vec![" agent:td ".to_string(), String::new()]),
        )
        .with_announcement(IssueAnnouncementSync::enabled(
            IssueAnnouncementSyncOptions {
                agent_id: Some("td".to_string()),
                announcement_channel_id: Some("123".to_string()),
                complete_if_closed: true,
            },
        ));

        let result = finish_creation(None, request, created()).await;

        assert_eq!(result.mode, IssueCreationMode::Standard);
        assert_eq!(result.applied_labels, vec!["agent:td"]);
        assert_eq!(result.issue.number, 3742);
        assert_eq!(result.announcement.enabled, true);
        assert_eq!(
            result.announcement.error.as_deref(),
            Some("postgres pool unavailable for issue announcement")
        );
    }

    #[tokio::test]
    async fn github_only_creation_skips_route_specific_side_effects_explicitly() {
        let reason = "meeting issue creation stores issue_url locally and intentionally skips sync";
        let request = GitHubIssueCreateRequest::github_only(
            "meeting_issue_creation",
            "itismyfield/AgentDesk",
            prepared(vec![]),
            reason,
        );

        let result = finish_creation(None, request, created()).await;

        assert_eq!(result.mode, IssueCreationMode::GithubOnly);
        assert!(result.applied_labels.is_empty());
        assert_eq!(result.announcement.enabled, false);
        assert_eq!(result.announcement.skipped_reason.as_deref(), Some(reason));
    }
}
