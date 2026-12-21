use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use sqlx::PgPool;
use std::collections::HashSet;
use std::sync::OnceLock;

#[cfg(test)]
#[path = "sync/announcement_sync_tests.rs"]
mod announcement_sync_tests;
mod campaign_nodes;
mod open_issues;

const ISSUE_JSON_FIELDS: &str =
    "number,state,title,labels,body,url,closedAt,closedByPullRequestsReferences";
const PRIMARY_FETCH_LIMIT: u32 = 100;
const RECENTLY_CLOSED_FETCH_LIMIT: u32 = 50;
const RECENTLY_CLOSED_LOOKBACK_DAYS: i64 = 30;

/// Represents a GitHub issue as returned by `gh issue list --json`.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GhIssue {
    pub number: i64,
    pub state: String,
    pub title: String,
    #[serde(default)]
    pub labels: Vec<GhLabel>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default, rename = "closedAt")]
    pub closed_at: Option<String>,
    #[serde(default, rename = "closedByPullRequestsReferences")]
    pub closed_by_pull_requests_references: Vec<GhPullRequestReference>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GhLabel {
    pub name: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GhPullRequestReference {
    pub number: Option<i64>,
    pub url: Option<String>,
}

/// Fetch open issues for a repo via `gh` CLI.
/// Returns parsed issues or an error if `gh` is unavailable / fails.
pub fn fetch_issues(repo: &str) -> Result<Vec<GhIssue>, String> {
    fetch_issues_with(super::adapter(), repo)
}

pub(crate) fn fetch_issues_with(
    adapter: &dyn super::GitHubAdapter,
    repo: &str,
) -> Result<Vec<GhIssue>, String> {
    fetch_issues_with_cutoff(adapter, repo, Utc::now().date_naive())
}

fn fetch_issues_with_cutoff(
    adapter: &dyn super::GitHubAdapter,
    repo: &str,
    today: NaiveDate,
) -> Result<Vec<GhIssue>, String> {
    let mut issues = fetch_issue_batch(adapter, repo, "all", PRIMARY_FETCH_LIMIT, None)?;
    let recent_closed_search = recent_closed_search_query(today);
    let recent_closed = fetch_issue_batch(
        adapter,
        repo,
        "closed",
        RECENTLY_CLOSED_FETCH_LIMIT,
        Some(recent_closed_search.as_str()),
    )?;
    merge_unique_issues(&mut issues, recent_closed);
    Ok(issues)
}

fn fetch_issue_batch(
    adapter: &dyn super::GitHubAdapter,
    repo: &str,
    state: &str,
    limit: u32,
    search: Option<&str>,
) -> Result<Vec<GhIssue>, String> {
    let limit_text = limit.to_string();
    let mut args = vec![
        "issue",
        "list",
        "--repo",
        repo,
        "--json",
        ISSUE_JSON_FIELDS,
        "--limit",
        limit_text.as_str(),
        "--state",
        state,
    ];
    if let Some(search) = search {
        args.extend(["--search", search]);
    }

    let output = adapter.run(&args)?;
    serde_json::from_str::<Vec<GhIssue>>(&output)
        .map_err(|e| format!("failed to parse gh output: {e}"))
}

fn recent_closed_search_query(today: NaiveDate) -> String {
    let cutoff = today - ChronoDuration::days(RECENTLY_CLOSED_LOOKBACK_DAYS);
    format!("closed:>{} sort:updated-desc", cutoff.format("%Y-%m-%d"))
}

fn merge_unique_issues(target: &mut Vec<GhIssue>, extras: Vec<GhIssue>) {
    let mut seen: HashSet<i64> = target.iter().map(|issue| issue.number).collect();
    target.extend(extras.into_iter().filter(|issue| seen.insert(issue.number)));
}

/// Repos for which we've already emitted the "no repo_dirs mapping" WARN.
/// When a repo lacks an `agentdesk.yaml` `repo_dirs` entry, mainline sync runs
/// every ~10 minutes and would otherwise spam an identical WARN forever (#3566).
/// We log once per repo_id at WARN, then drop to DEBUG. A new/misconfigured
/// repo_id still WARNs on its first cycle. Reset on process restart (intended).
static REPO_MAPPING_WARN_SENT: OnceLock<dashmap::DashSet<String>> = OnceLock::new();

fn mainline_issue_numbers_for_repo(repo: &str) -> Vec<i64> {
    let repo_dir = match crate::services::platform::shell::resolve_repo_dir_for_target(Some(repo)) {
        Ok(Some(repo_dir)) => repo_dir,
        Ok(None) => {
            tracing::debug!("[github-sync] {repo}: repo dir unavailable for mainline sync");
            return Vec::new();
        }
        Err(error) => {
            // Only the genuine "no repo_dirs mapping" failure is benign/noisy and
            // safe to rate-suppress. Persistent misconfiguration errors — invalid
            // mapped dir, non-git worktree, wrong remote — must keep WARNing with an
            // accurate label so they aren't hidden behind a "no mapping" message (#3566).
            if crate::services::platform::shell::is_no_repo_mapping_error(&error) {
                let warned = REPO_MAPPING_WARN_SENT.get_or_init(dashmap::DashSet::new);
                if warned.insert(repo.to_string()) {
                    tracing::warn!(
                        "[github-sync] {repo}: repo dir resolution failed for mainline sync (no repo_dirs mapping); suppressing further repeats — {error}"
                    );
                } else {
                    tracing::debug!(
                        "[github-sync] {repo}: repo dir resolution failed (no mapping, suppressed): {error}"
                    );
                }
            } else {
                tracing::warn!(
                    "[github-sync] {repo}: repo dir resolution failed for mainline sync (misconfiguration): {error}"
                );
            }
            return Vec::new();
        }
    };

    match crate::services::platform::shell::git_mainline_issue_numbers(&repo_dir) {
        Ok(numbers) => numbers,
        Err(error) => {
            tracing::warn!("[github-sync] {repo}: mainline commit scan failed: {error}");
            Vec::new()
        }
    }
}

pub async fn sync_github_issues_for_repo_pg(
    pool: &PgPool,
    repo: &str,
    issues: &[GhIssue],
) -> Result<crate::db::campaigns::issue_sync::IssueSyncReport, String> {
    sync_github_issues_for_repo_pg_with_adapter(pool, repo, issues, super::adapter()).await
}

pub async fn sync_github_issues_for_repo_pg_with_adapter(
    pool: &PgPool,
    repo: &str,
    issues: &[GhIssue],
    adapter: &dyn super::GitHubAdapter,
) -> Result<crate::db::campaigns::issue_sync::IssueSyncReport, String> {
    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        pool,
        repo,
        issues,
        adapter,
        mainline_issue_numbers_for_repo,
    )
    .await
}

async fn sync_github_issues_for_repo_pg_with_adapter_and_mainline<F>(
    pool: &PgPool,
    repo: &str,
    issues: &[GhIssue],
    adapter: &dyn super::GitHubAdapter,
    mainline_scanner: F,
) -> Result<crate::db::campaigns::issue_sync::IssueSyncReport, String>
where
    F: FnOnce(&str) -> Vec<i64>,
{
    complete_open_issue_announcements_pg(pool, repo, issues, mainline_scanner).await;

    let updated = sqlx::query("UPDATE github_repos SET last_synced_at = NOW() WHERE id = $1")
        .bind(repo)
        .execute(pool)
        .await;
    open_issues::refresh_open_issues(pool, repo, adapter).await;
    let campaign_nodes = campaign_nodes::sync_campaign_nodes(pool, repo, issues, adapter).await;
    updated.map_err(|error| format!("update last_synced_at: {error}"))?;
    Ok(campaign_nodes)
}

async fn complete_open_issue_announcements_pg<F>(
    pool: &PgPool,
    repo: &str,
    issues: &[GhIssue],
    mainline_scanner: F,
) where
    F: FnOnce(&str) -> Vec<i64>,
{
    let mut open_announcements =
        match crate::services::issue_announcements::load_open_announcements_for_repo_pg(pool, repo)
            .await
        {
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

    for issue in issues.iter().filter(|issue| issue.state == "CLOSED") {
        let Some(row) = open_announcements.remove(&issue.number) else {
            continue;
        };
        let event = issue_completion_event(repo, issue);
        if let Err(error) =
            crate::services::issue_announcements::complete_loaded_issue_announcement_pg(
                pool, &row, &event,
            )
            .await
        {
            tracing::warn!(
                "[github-sync] {repo}#{}: issue announcement completion edit failed: {error}",
                issue.number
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
        let event = crate::services::issue_announcements::IssueCompletionEvent {
            repo: repo.to_string(),
            issue_number,
            title: None,
            kind: crate::services::issue_announcements::IssueCompletionKind::Merged,
            pr_number: None,
            pr_url: None,
        };
        if let Err(error) =
            crate::services::issue_announcements::complete_loaded_issue_announcement_pg(
                pool, &row, &event,
            )
            .await
        {
            tracing::warn!(
                "[github-sync] {repo}#{issue_number}: mainline issue announcement completion edit failed: {error}"
            );
        }
        if open_announcements.is_empty() {
            break;
        }
    }
}

fn issue_completion_event(
    repo: &str,
    issue: &GhIssue,
) -> crate::services::issue_announcements::IssueCompletionEvent {
    let first_pr = issue.closed_by_pull_requests_references.first();
    let kind = if first_pr.is_some() {
        crate::services::issue_announcements::IssueCompletionKind::Merged
    } else {
        crate::services::issue_announcements::IssueCompletionKind::Closed
    };
    crate::services::issue_announcements::IssueCompletionEvent {
        repo: repo.to_string(),
        issue_number: issue.number,
        title: Some(issue.title.clone()),
        kind,
        pr_number: first_pr.and_then(|pr| pr.number),
        pr_url: first_pr.and_then(|pr| pr.url.clone()),
    }
}

fn parse_repo_owner_name(repo: &str) -> Result<(&str, &str), String> {
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| format!("repo id '{repo}' is not in owner/name form"))?;
    if owner.trim().is_empty() || name.trim().is_empty() || name.contains('/') {
        return Err(format!("repo id '{repo}' is not in owner/name form"));
    }
    Ok((owner, name))
}
