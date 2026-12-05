use std::sync::Arc;

use sqlx::PgPool;

use super::{
    record_periodic_job_execution_pg, release_pg_singleton_lock, try_acquire_pg_singleton_lock,
};

const GITHUB_SYNC_ADVISORY_LOCK_ID: i64 = 7_801_002;
// Preserve the target used before the loop moved out of the server module.
const TRACING_TARGET: &str = "agentdesk::server";

/// Background task that periodically syncs GitHub issues for all registered repos.
pub(super) async fn github_sync_loop(pg_pool: Arc<PgPool>, interval_minutes: u64) {
    use std::time::Duration;

    if !crate::github::gh_available() {
        tracing::warn!(target: TRACING_TARGET, "[github-sync] gh CLI not available — periodic sync disabled");
        return;
    }

    tracing::info!(
        target: TRACING_TARGET,
        "[github-sync] Periodic sync enabled (every {} minutes)",
        interval_minutes
    );

    let interval = Duration::from_secs(interval_minutes * 60);

    loop {
        tokio::time::sleep(interval).await;
        let sync_start = std::time::Instant::now();

        let mut advisory_lock = match try_acquire_pg_singleton_lock(
            &pg_pool,
            GITHUB_SYNC_ADVISORY_LOCK_ID,
            "github-sync",
        )
        .await
        {
            Ok(Some(conn)) => Some(conn),
            Ok(None) => {
                tracing::debug!(target: TRACING_TARGET, "[github-sync] skipped: advisory lock held elsewhere");
                continue;
            }
            Err(error) => {
                tracing::warn!(target: TRACING_TARGET, "[github-sync] advisory lock failed: {error}");
                continue;
            }
        };

        tracing::debug!(target: TRACING_TARGET, "[github-sync] Running periodic sync...");

        let repos = match crate::github::list_repos_pg(&pg_pool).await {
            Ok(repos) => repos,
            Err(error) => {
                tracing::error!(target: TRACING_TARGET, "[github-sync] Failed to list repos from PG: {error}");
                record_periodic_job_execution_pg(
                    &pg_pool,
                    "github_sync",
                    "error",
                    sync_start.elapsed(),
                )
                .await;
                if let Some(conn) = advisory_lock.take() {
                    release_pg_singleton_lock(conn, GITHUB_SYNC_ADVISORY_LOCK_ID, "github-sync")
                        .await;
                }
                continue;
            }
        };

        let mut had_errors = false;
        for repo in &repos {
            if !repo.sync_enabled {
                continue;
            }

            let issues = match crate::github::sync::fetch_issues(&repo.id) {
                Ok(i) => i,
                Err(e) => {
                    tracing::warn!(target: TRACING_TARGET, "[github-sync] Fetch failed for {}: {e}", repo.id);
                    had_errors = true;
                    continue;
                }
            };

            match crate::github::triage::triage_new_issues_pg(&pg_pool, &repo.id, &issues).await {
                Ok(count) if count > 0 => {
                    tracing::info!(target: TRACING_TARGET, "[github-sync] Triaged {count} new issues for {}", repo.id);
                }
                Err(error) => {
                    tracing::warn!(target: TRACING_TARGET, "[github-sync] Triage failed for {}: {error}", repo.id);
                    had_errors = true;
                }
                _ => {}
            }

            match crate::github::sync::sync_github_issues_for_repo_pg(&pg_pool, &repo.id, &issues)
                .await
            {
                Ok(result) => {
                    if result.campaign_nodes.failed() {
                        tracing::warn!(
                            target: TRACING_TARGET,
                            "[github-sync] {}: campaign node sync failed: {:?}",
                            repo.id,
                            result.campaign_nodes
                        );
                        had_errors = true;
                    }
                    if result.closed_count > 0
                        || result.inconsistency_count > 0
                        || result.stale_card_issue_check_count > 0
                        || result.stale_card_issue_error_count > 0
                    {
                        tracing::info!(
                            target: TRACING_TARGET,
                            "[github-sync] {}: closed={}, inconsistencies={}, stale_issue_checks={}, stale_issue_batches={}, stale_issue_errors={}",
                            repo.id,
                            result.closed_count,
                            result.inconsistency_count,
                            result.stale_card_issue_check_count,
                            result.stale_card_issue_batch_count,
                            result.stale_card_issue_error_count
                        );
                    }
                }
                Err(error) => {
                    tracing::error!(target: TRACING_TARGET, "[github-sync] Sync failed for {}: {error}", repo.id);
                    had_errors = true;
                }
            }
        }

        record_periodic_job_execution_pg(
            &pg_pool,
            "github_sync",
            if had_errors { "error" } else { "ok" },
            sync_start.elapsed(),
        )
        .await;

        if let Some(conn) = advisory_lock.take() {
            release_pg_singleton_lock(conn, GITHUB_SYNC_ADVISORY_LOCK_ID, "github-sync").await;
        }
    }
}
