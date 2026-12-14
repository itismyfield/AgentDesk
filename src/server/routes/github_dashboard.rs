use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use super::respond::{Reply, ok};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::github;

// ── Query types ─────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct IssuesQuery {
    pub repo: Option<String>,
    pub state: Option<String>,
    pub limit: Option<u32>,
}

// ── GET /api/github-repos ───────────────────────────────────────

/// Dashboard-oriented repo list via `gh` CLI.
/// Returns `{ viewer_login, repos }`.
pub async fn list_repos(State(_state): State<AppState>) -> Json<serde_json::Value> {
    if !github::gh_available() {
        return Json(json!({
            "viewer_login": "unknown",
            "repos": [],
            "error": "gh CLI is not available"
        }));
    }

    let viewer_login = github::viewer_login().unwrap_or_else(|_| "unknown".to_string());
    let repos = github::list_dashboard_repos().ok();
    let repos = repos.and_then(|repos| serde_json::to_value(repos).ok());
    let repos = repos.unwrap_or_else(|| json!([]));

    Json(json!({
        "viewer_login": viewer_login,
        "repos": repos,
    }))
}

// ── GET /api/github-issues ──────────────────────────────────────

/// List GitHub issues for a given repo via `gh issue list`.
/// Query params: `repo` (required for results), `state` (default "open"), `limit` (default 20).
pub async fn list_issues(
    State(_state): State<AppState>,
    Query(params): Query<IssuesQuery>,
) -> Json<serde_json::Value> {
    let repo = match params.repo {
        Some(r) if !r.is_empty() => r,
        _ => {
            return Json(json!({
                "issues": [],
                "repo": "",
                "error": "query param 'repo' is required"
            }));
        }
    };

    if !github::gh_available() {
        return Json(json!({
            "issues": [],
            "repo": repo,
            "error": "gh CLI is not available"
        }));
    }

    let state_filter = params.state.unwrap_or_else(|| "open".to_string());
    let limit = params.limit.unwrap_or(20);

    let issues = github::list_issue_summaries(&repo, &state_filter, limit).ok();
    let issues = issues.and_then(|entries| serde_json::to_value(entries).ok());
    let issues = issues.unwrap_or_else(|| json!([]));

    Json(json!({
        "issues": issues,
        "repo": repo,
    }))
}

// ── PATCH /api/github-issues/:owner/:repo/:number/close ─────────

/// Close a GitHub issue via `gh issue close`.
pub async fn close_issue(
    State(_state): State<AppState>,
    Path((owner, repo, number)): Path<(String, String, u64)>,
) -> AppResult<Reply> {
    let full_repo = format!("{owner}/{repo}");

    if !github::gh_available() {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "gh CLI is not available",
        ));
    }

    Ok(match github::close_issue(&full_repo, number as i64) {
        Ok(_) => ok(json!({"ok": true, "repo": full_repo, "number": number})),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"ok": false, "error": e, "repo": full_repo, "number": number})),
        ),
    })
}

// ── GET /api/github-closed-today ────────────────────────────────
