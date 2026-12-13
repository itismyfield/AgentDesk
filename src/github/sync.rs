use crate::services::auto_queue::transactions;
use chrono::{Duration as ChronoDuration, NaiveDate, Utc};
use sqlx::{PgPool, Row};
use std::collections::HashSet;
use std::sync::OnceLock;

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
    for issue in issues.iter().filter(|issue| issue.state == "CLOSED") {
        let event = issue_completion_event(repo, issue);
        if let Err(error) =
            crate::services::issue_announcements::complete_issue_announcement_pg(pool, event).await
        {
            tracing::warn!(
                "[github-sync] {repo}#{}: issue announcement completion edit failed: {error}",
                issue.number
            );
        }
    }

    for issue_number in mainline_issue_numbers_for_repo(repo) {
        let event = crate::services::issue_announcements::IssueCompletionEvent {
            repo: repo.to_string(),
            issue_number,
            title: None,
            kind: crate::services::issue_announcements::IssueCompletionKind::Merged,
            pr_number: None,
            pr_url: None,
        };
        if let Err(error) =
            crate::services::issue_announcements::complete_issue_announcement_pg(pool, event).await
        {
            tracing::warn!(
                "[github-sync] {repo}#{issue_number}: mainline issue announcement completion edit failed: {error}"
            );
        }
    }

    let updated = sqlx::query("UPDATE github_repos SET last_synced_at = NOW() WHERE id = $1")
        .bind(repo)
        .execute(pool)
        .await;
    open_issues::refresh_open_issues(pool, repo, adapter).await;
    let campaign_nodes = campaign_nodes::sync_campaign_nodes(pool, repo, issues, adapter).await;
    updated.map_err(|error| format!("update last_synced_at: {error}"))?;
    Ok(campaign_nodes)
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

pub(crate) async fn sync_auto_queue_terminal_on_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    card_id: &str,
) -> Result<(), String> {
    // Keep this sync limited to entry cleanup. Run completion and phase-gate
    // decisions for `done` entries are handled by the auto-queue policy hook
    // (#815 handoff). `skipped` pending entries are finalized inline by
    // `update_entry_status_on_pg_tx` — see explicit sweep at the end for why
    // we still fall back to `maybe_finalize_run_if_ready_pg` for those runs.
    let terminal_rows = sqlx::query(
        "SELECT id, run_id, status
         FROM auto_queue_entries
         WHERE kanban_card_id = $1 AND status IN ('dispatched', 'failed')",
    )
    .bind(card_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| format!("load dispatched auto-queue entries for {card_id}: {error}"))?;

    let mut done_run_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    for row in terminal_rows {
        let entry_id: String = row
            .try_get("id")
            .map_err(|error| format!("read terminal auto-queue entry id: {error}"))?;
        let entry_status: String = row
            .try_get("status")
            .map_err(|error| format!("read terminal auto-queue entry status: {error}"))?;
        if let Ok(Some(run_id)) = row.try_get::<Option<String>, _>("run_id") {
            done_run_ids.insert(run_id);
        }
        if entry_status == crate::db::auto_queue::ENTRY_STATUS_FAILED {
            transactions::update_entry_status_on_pg_tx(
                tx,
                &entry_id,
                crate::db::auto_queue::ENTRY_STATUS_DONE,
                "card_terminal",
                &crate::db::auto_queue::EntryStatusUpdateOptions::default(),
            )
            .await?;
        } else {
            sqlx::query(
                "UPDATE auto_queue_entries
                 SET status = 'done',
                     completed_at = NOW()
                 WHERE id = $1 AND status = 'dispatched'",
            )
            .bind(&entry_id)
            .execute(&mut **tx)
            .await
            .map_err(|error| format!("mark auto-queue entry {entry_id} done: {error}"))?;
            record_auto_queue_transition_on_pg(
                tx,
                &entry_id,
                crate::db::auto_queue::ENTRY_STATUS_DISPATCHED,
                crate::db::auto_queue::ENTRY_STATUS_DONE,
                "card_terminal",
            )
            .await?;
        }
    }

    let pending_rows = sqlx::query(
        "SELECT id, run_id
         FROM auto_queue_entries
         WHERE kanban_card_id = $1
           AND status = 'pending'
           AND run_id IN (
               SELECT id FROM auto_queue_runs WHERE status IN ('active', 'paused')
           )",
    )
    .bind(card_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| format!("load pending auto-queue entries for {card_id}: {error}"))?;

    let mut pending_run_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    for row in pending_rows {
        let entry_id: String = row
            .try_get("id")
            .map_err(|error| format!("read pending auto-queue entry id: {error}"))?;
        if let Ok(Some(run_id)) = row.try_get::<Option<String>, _>("run_id") {
            pending_run_ids.insert(run_id);
        }
        transactions::update_entry_status_on_pg_tx(
            tx,
            &entry_id,
            crate::db::auto_queue::ENTRY_STATUS_SKIPPED,
            "card_terminal_pending_cleanup",
            &crate::db::auto_queue::EntryStatusUpdateOptions::default(),
        )
        .await?;
    }

    // #1019: PG github-sync's close path never fires the auto-queue policy
    // hook, so we cannot rely on it to finalize a run after its last
    // `skipped` entry is recorded. `update_entry_status_on_pg_tx` already
    // attempts finalization inline, but an explicit sweep per-affected-run
    // here keeps the invariant defensively ordered even if a concurrent
    // update earlier in the tx races the inline check — making the CI
    // `_pg` lane deterministic.
    for run_id in pending_run_ids {
        let _ = transactions::maybe_finalize_run_if_ready_pg(tx, &run_id).await?;
    }

    // PG GitHub sync does not receive a PolicyEngine, so it cannot fire the
    // `OnCardTerminal` phase-gate policy path. Review-disabled runs explicitly
    // opt out of that gate, so complete them here once the last dispatched
    // entry has been marked done.
    for run_id in done_run_ids {
        if auto_queue_run_review_disabled_on_pg(tx, &run_id).await? {
            let _ = transactions::maybe_finalize_run_if_ready_pg(tx, &run_id).await?;
        }
    }

    Ok(())
}

async fn auto_queue_run_review_disabled_on_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: &str,
) -> Result<bool, String> {
    let review_mode = sqlx::query_scalar::<_, Option<String>>(
        "SELECT review_mode FROM auto_queue_runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| format!("load auto-queue review mode for run {run_id}: {error}"))?
    .flatten();

    Ok(review_mode.as_deref().unwrap_or("enabled") == "disabled")
}

async fn record_auto_queue_transition_on_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    entry_id: &str,
    from_status: &str,
    to_status: &str,
    trigger_source: &str,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO auto_queue_entry_transitions (
            entry_id, from_status, to_status, trigger_source
         )
         VALUES ($1, $2, $3, $4)",
    )
    .bind(entry_id)
    .bind(from_status)
    .bind(to_status)
    .bind(trigger_source)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("record auto-queue transition for {entry_id}: {error}"))?;
    Ok(())
}

pub(crate) async fn sync_review_state_on_pg(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    card_id: &str,
    state: &str,
) -> Result<(), String> {
    if state == "clear_verdict" {
        sqlx::query(
            "UPDATE card_review_state
             SET last_verdict = NULL,
                 updated_at = NOW()
             WHERE card_id = $1",
        )
        .bind(card_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| format!("clear review verdict for {card_id}: {error}"))?;
        return Ok(());
    }

    sqlx::query(
        "INSERT INTO card_review_state (
            card_id, state, review_round, last_verdict, last_decision,
            pending_dispatch_id, approach_change_round, session_reset_round,
            review_entered_at, updated_at
         )
         VALUES (
            $1,
            $2,
            COALESCE((SELECT COALESCE(review_round, 0) FROM kanban_cards WHERE id = $1), 0),
            NULL,
            NULL,
            NULL,
            NULL,
            NULL,
            CASE WHEN $2 = 'reviewing' THEN NOW() ELSE NULL END,
            NOW()
         )
         ON CONFLICT (card_id) DO UPDATE
         SET state = EXCLUDED.state,
             pending_dispatch_id = CASE
                 WHEN EXCLUDED.state = 'suggestion_pending' THEN card_review_state.pending_dispatch_id
                 ELSE NULL
             END,
             review_entered_at = CASE
                 WHEN EXCLUDED.state = 'reviewing' THEN COALESCE(card_review_state.review_entered_at, NOW())
                 ELSE card_review_state.review_entered_at
             END,
             updated_at = NOW()",
    )
    .bind(card_id)
    .bind(state)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("sync review state for {card_id}: {error}"))?;

    Ok(())
}
