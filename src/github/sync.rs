use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use sqlx::PgPool;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use crate::db::campaigns::stale::OPEN_ISSUES_REFRESHED_AT_KEY;
use crate::db::projects::{self, Control, Project, ProjectStatus, Workspaces};

mod campaign_nodes;
mod pull_requests;
mod sub_issues;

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
    let repo_dir = match crate::services::git::resolve_repo_dir_for_target(Some(repo)) {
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
            if crate::services::git::is_no_repo_mapping_error(&error) {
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

    match crate::services::git::git_mainline_issue_numbers(&repo_dir) {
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
    crate::services::issue_announcements::complete_open_issue_announcements_pg(
        pool,
        repo,
        || {
            issues
                .iter()
                .filter(|issue| issue.state == "CLOSED")
                .map(|issue| issue_completion_event(repo, issue))
                .collect()
        },
        mainline_scanner,
    )
    .await;

    let updated = sqlx::query("UPDATE github_repos SET last_synced_at = NOW() WHERE id = $1")
        .bind(repo)
        .execute(pool)
        .await;
    refresh_open_issues(pool, repo, adapter).await;
    let campaign_nodes = campaign_nodes::sync_campaign_nodes(pool, repo, issues, adapter).await;
    updated.map_err(|error| format!("update last_synced_at: {error}"))?;
    Ok(campaign_nodes)
}

const UNREACHABLE: &str = "github_unreachable";
const UNSAVED: &str = "github_sync_failed";

pub async fn sync_projects(pool: &PgPool, repo: Option<&str>) {
    if let Some(config) = crate::config::snapshot() {
        sync_projects_with_adapter(pool, &config.workspaces, repo, super::adapter()).await;
    }
}

pub async fn sync_projects_with_adapter(
    pool: &PgPool,
    workspaces: &Workspaces,
    repo: Option<&str>,
    adapter: &dyn super::GitHubAdapter,
) {
    let listed = sqlx::query_as::<_, (sqlx::types::Json<Project>, Vec<String>)>(
        "SELECT to_jsonb(p), ARRAY(SELECT lower(id) FROM github_repos
                WHERE sync_enabled = false AND lower(id) IS DISTINCT FROM lower($1))
         FROM projects p
         WHERE (p.umbrella_issue IS NULL OR p.repo = lower($1) OR EXISTS (
                SELECT FROM github_repos r WHERE lower(r.id) = p.repo AND r.sync_enabled IS NOT FALSE))
           AND ($1::TEXT IS NULL OR p.repo = lower($1) OR EXISTS (
                SELECT FROM project_items i WHERE i.project_id = p.id AND i.repo = lower($1)))
         ORDER BY p.id",
    ).bind(repo).fetch_all(pool).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "projects not listed for sync");
        Vec::new()
    });
    for (project, muted) in &listed {
        if let Err(error) = follow_project(pool, workspaces, project, adapter, muted).await {
            tracing::warn!(project = %project.id, %error, "project not synced");
        }
    }
}

pub async fn sync_project(
    pool: &PgPool,
    workspaces: &Workspaces,
    id: &str,
) -> Result<(), anyhow::Error> {
    let project = projects::find(&mut *pool.acquire().await?, id).await?;
    follow_project(pool, workspaces, &project, super::adapter(), &[]).await
}

async fn follow_project(
    pool: &PgPool,
    workspaces: &Workspaces,
    project: &Project,
    adapter: &dyn super::GitHubAdapter,
    muted: &[String],
) -> Result<(), anyhow::Error> {
    if project.status != ProjectStatus::Archived && project.control != Control::Stopping {
        let read_at = Utc::now();
        let seen = async {
            let umbrella = sub_issues::read_project(adapter, project).await?;
            let pulls = pull_requests::read(pool, adapter, &project.id, muted).await?;
            anyhow::Ok((umbrella, pulls))
        };
        let (reason, synced) = match seen.await {
            Ok(seen) => {
                let saved = sub_issues::save_project(pool, workspaces, project, read_at, seen);
                (UNSAVED, saved.await)
            }
            Err(error) => (UNREACHABLE, Err(error)),
        };
        if let Err(error) = synced {
            sqlx::query(
                "UPDATE projects SET github_error = $2
                 WHERE id = $1 AND COALESCE(github_synced_at < $3, true)
                   AND (repo, umbrella_issue) IS NOT DISTINCT FROM ($4, $5)
                   AND github_error IS DISTINCT FROM $2",
            )
            .bind(&project.id)
            .bind(reason)
            .bind(read_at)
            .bind(&project.repo)
            .bind(project.umbrella_issue)
            .execute(pool)
            .await?;
            return Err(error);
        }
    }
    sub_issues::move_parents(pool, adapter, &project.id, muted).await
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

const OPEN_ISSUE_LIMIT: usize = 1000;
const OPEN_ISSUE_READ_TIMEOUT_SECS: u64 = 60;

#[derive(serde::Deserialize)]
struct OpenIssue {
    number: i64,
    title: String,
    url: String,
    #[serde(default)]
    labels: Vec<GhLabel>,
}

async fn refresh_open_issues(pool: &PgPool, repo: &str, adapter: &dyn super::GitHubAdapter) {
    if let Err(error) = replace_open_issues(pool, repo, adapter).await {
        tracing::warn!("[github-sync] {repo}: open issue snapshot kept: {error}");
    }
}

async fn replace_open_issues(
    pool: &PgPool,
    repo: &str,
    adapter: &dyn super::GitHubAdapter,
) -> Result<(), String> {
    let read_at = Utc::now();
    let args = [
        "issue",
        "list",
        "--repo",
        repo,
        "--state",
        "open",
        "--limit",
        &OPEN_ISSUE_LIMIT.to_string(),
        "--json",
        "number,title,url,labels",
    ]
    .map(str::to_owned)
    .to_vec();
    let output = adapter
        .run_async(
            args,
            Duration::from_secs(OPEN_ISSUE_READ_TIMEOUT_SECS),
            format!("github open issue list timed out for {repo}"),
        )
        .await?;
    let issues: Vec<OpenIssue> =
        serde_json::from_str(&output).map_err(|e| format!("parse open issue list: {e}"))?;
    if issues.len() >= OPEN_ISSUE_LIMIT {
        return Err(format!("open issue list truncated at {OPEN_ISSUE_LIMIT}"));
    }
    let repo_id = repo.to_lowercase();
    let numbers: Vec<_> = issues.iter().map(|issue| issue.number).collect();
    let titles: Vec<_> = issues.iter().map(|issue| issue.title.as_str()).collect();
    let urls: Vec<_> = issues.iter().map(|issue| issue.url.as_str()).collect();
    let labels = issues.iter().map(|issue| {
        let names = issue.labels.iter().map(|label| &label.name);
        serde_json::json!(names.collect::<std::collections::BTreeSet<_>>())
    });
    let labels: Vec<_> = labels.collect();
    let db = |error: sqlx::Error| format!("replace open issue snapshot: {error}");
    let mut tx = pool.begin().await.map_err(db)?;
    let claimed = sqlx::query(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value
         WHERE kv_meta.value::TIMESTAMPTZ < EXCLUDED.value::TIMESTAMPTZ",
    )
    .bind(format!("{OPEN_ISSUES_REFRESHED_AT_KEY}{repo_id}"))
    .bind(read_at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    if claimed.rows_affected() == 0 {
        return Ok(());
    }
    sqlx::query("DELETE FROM github_open_issues WHERE repo_id = $1 AND issue_number <> ALL($2)")
        .bind(&repo_id)
        .bind(&numbers)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query(
        "INSERT INTO github_open_issues (repo_id, issue_number, title, url, observed_at, labels)
         SELECT $1, i.number, i.title, i.url, $5, ARRAY(SELECT jsonb_array_elements_text(i.labels))
         FROM UNNEST($2::BIGINT[], $3::TEXT[], $4::TEXT[], $6::JSONB[]) AS i(number, title, url, labels)
         ON CONFLICT (repo_id, issue_number) DO UPDATE
         SET title = EXCLUDED.title, url = EXCLUDED.url, observed_at = EXCLUDED.observed_at,
             labels = EXCLUDED.labels",
    )
    .bind(&repo_id)
    .bind(&numbers)
    .bind(&titles)
    .bind(&urls)
    .bind(read_at)
    .bind(&labels)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)
}
