use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;

use crate::db::campaigns::stale::OPEN_ISSUES_REFRESHED_AT_KEY;
use crate::github::GitHubAdapter;

const OPEN_ISSUE_LIMIT: usize = 1000;
const OPEN_ISSUE_READ_TIMEOUT_SECS: u64 = 60;

#[derive(serde::Deserialize)]
struct OpenIssue {
    number: i64,
    title: String,
    url: String,
}

pub(super) async fn refresh_open_issues(pool: &PgPool, repo: &str, adapter: &dyn GitHubAdapter) {
    if let Err(error) = refresh(pool, repo, adapter).await {
        tracing::warn!("[github-sync] {repo}: open issue snapshot kept: {error}");
    }
}

async fn refresh(pool: &PgPool, repo: &str, adapter: &dyn GitHubAdapter) -> Result<(), String> {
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
        "number,title,url",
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
        "INSERT INTO github_open_issues (repo_id, issue_number, title, url, observed_at)
         SELECT $1, i.number, i.title, i.url, $5
         FROM UNNEST($2::BIGINT[], $3::TEXT[], $4::TEXT[]) AS i(number, title, url)
         ON CONFLICT (repo_id, issue_number) DO UPDATE
         SET title = EXCLUDED.title, url = EXCLUDED.url, observed_at = EXCLUDED.observed_at",
    )
    .bind(&repo_id)
    .bind(&numbers)
    .bind(&titles)
    .bind(&urls)
    .bind(read_at)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)
}
