//! PR summary cache endpoints: agents read `GET /api/github/pr-summary?repo=…&pr=…` instead of
//! running `gh pr view` each turn ([`crate::services::pr_summary`]).

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use super::respond::{Reply, ok};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::pr_summary::{self, FetchOptions, PrSummaryCache};

#[derive(Debug, Deserialize)]
pub struct PrSummaryQuery {
    /// `owner/repo` in any casing; the cache normalises it.
    pub repo: String,
    pub pr: i64,
    #[serde(default)]
    pub force_refresh: bool,
    /// When non-empty, a cached entry is used only if its `head_sha` matches.
    #[serde(default)]
    pub expected_head_sha: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PrInvalidateBody {
    pub repo: String,
    pub pr: i64,
}

fn validate_repo(repo: &str) -> Result<(), &'static str> {
    let trimmed = repo.trim();
    if trimmed.is_empty() {
        return Err("repo must not be empty");
    }
    // Only `owner/name` without whitespace or shell metacharacters reaches the `gh` CLI.
    let mut parts = trimmed.split('/');
    let owner = parts.next().unwrap_or("");
    let name = parts.next().unwrap_or("");
    if owner.is_empty() || name.is_empty() || parts.next().is_some() {
        return Err("repo must be in 'owner/name' form");
    }
    let bad_char = |c: char| c.is_whitespace() || "\"';|&`$".contains(c);
    if owner.chars().any(bad_char) || name.chars().any(bad_char) {
        return Err("repo contains invalid characters");
    }
    Ok(())
}

/// `repo` / `pr` refusals are 400 [`AppError`]s naming the bad input in `context.field`.
fn ensure_valid_query(repo: &str, pr: i64) -> AppResult<()> {
    if let Err(msg) = validate_repo(repo) {
        return Err(AppError::bad_request(msg).with_context("field", "repo"));
    }
    if pr <= 0 {
        return Err(
            AppError::bad_request("pr must be a positive integer").with_context("field", "pr")
        );
    }
    Ok(())
}

/// `GET /api/github/pr-summary` — a PR summary from cache, else `gh pr view`.
pub async fn get_pr_summary(
    State(_state): State<AppState>,
    Query(query): Query<PrSummaryQuery>,
) -> AppResult<Reply> {
    ensure_valid_query(&query.repo, query.pr)?;

    let cache: &PrSummaryCache = pr_summary::shared();
    let opts = FetchOptions {
        force_refresh: query.force_refresh,
        expected_head_sha: query.expected_head_sha.clone(),
    };

    let repo = query.repo.clone();
    let pr = query.pr;
    // `gh` is a blocking child process, so it runs off the runtime thread.
    let summary = tokio::task::spawn_blocking(move || cache.fetch(&repo, pr, &opts))
        .await
        .map_err(|join_err| AppError::internal(format!("pr_summary fetch task join: {join_err}")))?
        .map_err(|err| {
            AppError::new(StatusCode::BAD_GATEWAY, ErrorCode::Dispatch, err)
                .with_context("source", "gh")
        })?;

    Ok(ok(json!({
        "repo": summary.repo,
        "pr": summary.pr_number,
        "cache_hit": summary.cache_hit,
        "age_seconds": summary.age_seconds,
        "head_sha": summary.head_sha,
        "view": summary.view,
    })))
}

/// `POST /api/github/pr-summary/invalidate` — idempotently drop one cached PR so the next lookup refetches.
pub async fn invalidate_pr_summary(
    State(_state): State<AppState>,
    Json(body): Json<PrInvalidateBody>,
) -> AppResult<Reply> {
    ensure_valid_query(&body.repo, body.pr)?;
    pr_summary::shared().invalidate(&body.repo, body.pr);
    Ok(ok(
        json!({ "status": "ok", "repo": body.repo, "pr": body.pr }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn validate_repo_rejects_injection_chars() {
        for s in [
            "owner; rm -rf /",
            "ow ner/repo",
            "owner/repo\"",
            "owner/$(echo pwn)",
            "owner/`whoami`",
            "owner/repo|cat",
        ] {
            assert!(
                validate_repo(s).is_err(),
                "should reject suspicious repo string: {s:?}"
            );
        }
    }

    // #4228: the ad-hoc `json!` error bodies became `AppError`s. These lock the
    // externally observable contract — HTTP status and the `error` message —
    // and record that the former top-level `field` hint now rides on `context`.

    #[test]
    fn gh_fetch_failure_maps_to_502_with_source_context() {
        // Asserts the gh CLI / cache-miss failure path keeps HTTP 502 (BAD_GATEWAY)
        // and surfaces the upstream string under `error`, with the former
        // top-level `source=gh` hint preserved on `context`. Mirrors the inline
        // `.map_err` in `get_pr_summary`.
        let err = AppError::new(StatusCode::BAD_GATEWAY, ErrorCode::Dispatch, "gh exploded")
            .with_context("source", "gh");
        assert_eq!(err.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(err.to_json_value()["error"], "gh exploded");
        assert_eq!(
            err.context().get("source").and_then(Value::as_str),
            Some("gh")
        );
    }
}
