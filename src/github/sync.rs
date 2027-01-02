use chrono::{DateTime, Duration as ChronoDuration, Utc};
use sqlx::PgPool;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

use super::{GH, GitHubAdapter};
use crate::db::campaigns::stale::OPEN_ISSUES_REFRESHED_AT_KEY;
use crate::db::projects::{self, Control, Project, Workspaces};
use crate::domain::pipeline::ProjectStatus;

mod campaign_nodes;
mod pull_requests;
mod sub_issues;

const ISSUE_JSON_FIELDS: &str =
    "number,state,stateReason,title,labels,body,url,closedAt,closedByPullRequestsReferences";
const PRIMARY_FETCH_LIMIT: u32 = 100;
const RECENTLY_CLOSED_FETCH_LIMIT: u32 = 50;
const RECENTLY_CLOSED_LOOKBACK_DAYS: i64 = 30;

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct GhIssue {
    pub number: i64,
    pub state: String,
    #[serde(default, rename = "stateReason")]
    pub state_reason: Option<String>,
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

pub struct FetchedIssues {
    pub issues: Vec<GhIssue>,
    watched: Vec<GhIssue>,
    observed_at: DateTime<Utc>,
}

pub async fn fetch_issues(repo: &str, pool: Option<&PgPool>) -> Result<FetchedIssues, String> {
    let observed_at = Utc::now();
    let cutoff = observed_at.date_naive() - ChronoDuration::days(RECENTLY_CLOSED_LOOKBACK_DAYS);
    let search = format!("closed:>{} sort:updated-desc", cutoff.format("%Y-%m-%d"));
    let waiting: Vec<i64> = if let Some(pool) = pool {
        sqlx::query_scalar(
            "SELECT DISTINCT (hold_condition->>'issue_number')::bigint FROM project_items
             WHERE hold_condition->>'kind' = 'issue_closed'
             AND lower(hold_condition->>'repo') = lower($1)",
        )
        .bind(repo)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("list waiting issues: {error}"))?
    } else {
        Vec::new()
    };
    let mut issues = fetch_issue_batch(repo, "all", PRIMARY_FETCH_LIMIT, None).await?;
    let (recent_closed, watched) = if waiting.is_empty() {
        (
            fetch_issue_batch(repo, "closed", RECENTLY_CLOSED_FETCH_LIMIT, Some(&search)).await?,
            Vec::new(),
        )
    } else {
        fetch_closed_with_waiting(repo, &search, &waiting).await?
    };
    let mut seen: HashSet<i64> = issues.iter().map(|issue| issue.number).collect();
    issues.extend(
        recent_closed
            .into_iter()
            .filter(|issue| seen.insert(issue.number)),
    );
    Ok(FetchedIssues {
        issues,
        watched,
        observed_at,
    })
}

async fn fetch_closed_with_waiting(
    repo: &str,
    search: &str,
    waiting: &[i64],
) -> Result<(Vec<GhIssue>, Vec<GhIssue>), String> {
    let (owner, name) = parse_repo_owner_name(repo)?;
    let mut query = format!(
        "query($owner: String!, $name: String!, $search: String!) {{
         search(type: ISSUE, query: $search, first: {RECENTLY_CLOSED_FETCH_LIMIT}) {{ nodes {{ ...IssueFields }} }}
         repository(owner: $owner, name: $name) {{"
    );
    for number in waiting {
        query.push_str(&format!(
            " n{number}: issue(number: {number}) {{ number title state stateReason }}"
        ));
    }
    query.push_str(
        " } } fragment IssueFields on Issue {
          number state stateReason title body url closedAt
          labels(first: 100) { nodes { name } }
          closedByPullRequestsReferences(first: 100, includeClosedPrs: true) { nodes { number url } }
         }",
    );
    let args = [
        "api",
        "graphql",
        "-f",
        &format!("query={query}"),
        "-f",
        &format!("owner={owner}"),
        "-f",
        &format!("name={name}"),
        "-f",
        &format!("search=repo:{repo} is:issue is:closed {search}"),
    ];
    let output = super::run_gh_output(&args, None).await?;
    let mut response: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("parse recent closed issues: {error}"))?;
    let missing_alias = |error: &serde_json::Value| {
        error["type"] == "NOT_FOUND"
            && error["path"][0] == "repository"
            && error["path"][1].as_str().is_some_and(|alias| {
                alias
                    .strip_prefix('n')
                    .and_then(|id| id.parse::<i64>().ok())
                    .is_some_and(|id| waiting.contains(&id))
            })
    };
    if !response["errors"].is_null()
        && !response["errors"]
            .as_array()
            .is_some_and(|errors| errors.iter().all(missing_alias))
    {
        return Err(format!(
            "read waiting and recent issues: {}",
            response["errors"]
        ));
    }
    if !output.status.success() && response["errors"].is_null() {
        return Err(format!("gh exited with {}", output.status));
    }
    let mut data = response["data"].take();
    let parse = |mut issue: serde_json::Value| {
        for field in ["labels", "closedByPullRequestsReferences"] {
            issue[field] = issue[field]["nodes"].take();
        }
        serde_json::from_value::<GhIssue>(issue).map_err(|error| error.to_string())
    };
    let recent = data["search"]["nodes"]
        .as_array_mut()
        .ok_or("missing recent closed issues")?
        .drain(..)
        .map(parse)
        .collect::<Result<Vec<_>, _>>()?;
    let watched = waiting
        .iter()
        .filter_map(|number| {
            let issue = data["repository"][format!("n{number}")].take();
            (!issue.is_null()).then(|| {
                serde_json::from_value::<GhIssue>(issue).map_err(|error| error.to_string())
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if watched.len() < waiting.len() {
        tracing::warn!("[github-sync] {repo}: waiting issue observation unavailable");
    }
    Ok((recent, watched))
}

async fn fetch_issue_batch(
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

    let output = super::run_gh(&args, None).await?;
    serde_json::from_str::<Vec<GhIssue>>(&output)
        .map_err(|e| format!("failed to parse gh output: {e}"))
}

static REPO_MAPPING_WARN_SENT: OnceLock<dashmap::DashSet<String>> = OnceLock::new();

fn mainline_issue_numbers_for_repo(repo: &str) -> Vec<i64> {
    let repo_dir = match crate::services::git::resolve_repo_dir_for_target(Some(repo)) {
        Ok(Some(repo_dir)) => repo_dir,
        Ok(None) => {
            tracing::debug!("[github-sync] {repo}: repo dir unavailable for mainline sync");
            return Vec::new();
        }
        Err(error) => {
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
    fetched: &FetchedIssues,
) -> Result<crate::db::campaigns::issue_sync::IssueSyncReport, String> {
    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        pool,
        repo,
        &fetched.issues,
        &GH,
        mainline_issue_numbers_for_repo,
        fetched.observed_at,
        &fetched.watched,
    )
    .await
}

pub async fn sync_github_issues_for_repo_pg_with_adapter(
    pool: &PgPool,
    repo: &str,
    issues: &[GhIssue],
    adapter: &dyn GitHubAdapter,
) -> Result<crate::db::campaigns::issue_sync::IssueSyncReport, String> {
    sync_github_issues_for_repo_pg_with_adapter_and_mainline(
        pool,
        repo,
        issues,
        adapter,
        mainline_issue_numbers_for_repo,
        Utc::now(),
        &[],
    )
    .await
}

async fn sync_github_issues_for_repo_pg_with_adapter_and_mainline<F>(
    pool: &PgPool,
    repo: &str,
    issues: &[GhIssue],
    adapter: &dyn GitHubAdapter,
    mainline_scanner: F,
    observed_at: DateTime<Utc>,
    watched: &[GhIssue],
) -> Result<crate::db::campaigns::issue_sync::IssueSyncReport, String>
where
    F: FnOnce(&str) -> Vec<i64> + Send + 'static,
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
    if let Err(error) = replace_open_issues(pool, repo, adapter, issues, watched, observed_at).await
    {
        tracing::warn!("[github-sync] {repo}: open issue snapshot kept: {error}");
        let mut conn = pool.acquire().await.map_err(|error| error.to_string())?;
        save_issue_states(&mut conn, repo, issues, watched, observed_at)
            .await
            .map_err(|error| format!("save github issue states: {error}"))?;
    }
    let campaign_nodes = campaign_nodes::sync_campaign_nodes(pool, repo, issues, adapter).await;
    updated.map_err(|error| format!("update last_synced_at: {error}"))?;
    Ok(campaign_nodes)
}

async fn save_issue_states(
    conn: &mut sqlx::PgConnection,
    repo: &str,
    listed: &[GhIssue],
    watched: &[GhIssue],
    observed_at: DateTime<Utc>,
) -> sqlx::Result<()> {
    let mut seen = HashSet::new();
    let issues: Vec<_> = watched
        .iter()
        .chain(listed)
        .filter(|issue| seen.insert(issue.number))
        .collect();
    let numbers: Vec<_> = issues.iter().map(|issue| issue.number).collect();
    let titles: Vec<_> = issues.iter().map(|issue| issue.title.as_str()).collect();
    let states: Vec<_> = issues
        .iter()
        .map(|issue| issue.state.to_uppercase())
        .collect();
    let reasons: Vec<_> = issues
        .iter()
        .map(|issue| issue.state_reason.as_deref())
        .collect();
    sqlx::query(
        "INSERT INTO github_issue_states (repo_id, issue_number, state, state_reason, title, observed_at)
         SELECT lower($1), number, state, reason, title, $6
         FROM UNNEST($2::BIGINT[], $3::TEXT[], $4::TEXT[], $5::TEXT[]) i(number, title, state, reason)
         ON CONFLICT (repo_id, issue_number) DO UPDATE
         SET state = EXCLUDED.state, state_reason = EXCLUDED.state_reason, title = EXCLUDED.title,
             observed_at = EXCLUDED.observed_at
         WHERE github_issue_states.observed_at <= EXCLUDED.observed_at",
    )
    .bind(repo)
    .bind(&numbers)
    .bind(&titles)
    .bind(&states)
    .bind(&reasons)
    .bind(observed_at)
    .execute(conn)
    .await?;
    Ok(())
}

const UNREACHABLE: &str = "github_unreachable";
const UNSAVED: &str = "github_sync_failed";

pub async fn sync_projects(pool: &PgPool, repo: Option<&str>) {
    if let Some(config) = crate::config::snapshot() {
        sync_projects_with_adapter(pool, &config.workspaces, repo, &GH).await;
    }
}

pub async fn sync_projects_with_adapter(
    pool: &PgPool,
    workspaces: &Workspaces,
    repo: Option<&str>,
    adapter: &dyn GitHubAdapter,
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
    follow_project(pool, workspaces, &project, &GH, &[]).await
}

async fn follow_project(
    pool: &PgPool,
    workspaces: &Workspaces,
    project: &Project,
    adapter: &dyn GitHubAdapter,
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

async fn replace_open_issues(
    pool: &PgPool,
    repo: &str,
    adapter: &dyn GitHubAdapter,
    fetched: &[GhIssue],
    watched: &[GhIssue],
    observed_at: DateTime<Utc>,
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
    let setting =
        crate::db::postgres::shared_config::Setting(OPEN_ISSUES_REFRESHED_AT_KEY, &repo_id);
    let refreshed_at = read_at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    if !crate::db::postgres::shared_config::advance_kv_meta_time(&mut *tx, setting, &refreshed_at)
        .await
        .map_err(db)?
    {
        save_issue_states(&mut tx, repo, fetched, watched, observed_at)
            .await
            .map_err(db)?;
        return tx.commit().await.map_err(db);
    }
    save_issue_states(&mut tx, repo, fetched, watched, observed_at)
        .await
        .map_err(db)?;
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
    sqlx::query(
        "INSERT INTO github_issue_states (repo_id, issue_number, state, title, observed_at)
         SELECT repo_id, issue_number, 'OPEN', title, observed_at FROM github_open_issues WHERE repo_id = $1
         ON CONFLICT (repo_id, issue_number) DO UPDATE
         SET state = EXCLUDED.state,
             state_reason = CASE WHEN github_issue_states.state = 'OPEN' THEN github_issue_states.state_reason END,
             title = EXCLUDED.title, observed_at = EXCLUDED.observed_at
         WHERE github_issue_states.observed_at <= EXCLUDED.observed_at",
    )
    .bind(&repo_id)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)
}
