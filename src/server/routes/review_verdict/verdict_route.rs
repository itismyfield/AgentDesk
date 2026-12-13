pub(crate) use crate::runtime_layout::is_valid_commit_sha;
use axum::{Extension, Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use super::super::{AppState, respond};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::provider::ProviderKind;
// #3037: `SubmitVerdictBody` / `VerdictItem` relocated to the services layer so
// service-side loopback callers no longer reach back into `crate::server`. axum
// `Json<T>` extraction is location-independent; the handler references the
// services path.
use crate::services::review_decision::SubmitVerdictBody;

#[derive(Clone)]
pub struct Preflight(());

#[cfg(test)]
pub(in crate::server::routes) fn preflight() -> Preflight {
    Preflight(())
}

fn verdict_error(status: StatusCode, body: serde_json::Value) -> AppError {
    let serde_json::Value::Object(body) = body else {
        return AppError::new(status, ErrorCode::Dispatch, "review verdict failed");
    };
    let message = body
        .get("error")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("review verdict failed")
        .to_string();
    body.into_iter().filter(|(key, _)| key != "error").fold(
        AppError::new(status, ErrorCode::Dispatch, message),
        |error, (key, value)| error.with_context(key, value),
    )
}

fn invalid_verdict(message: impl Into<String>) -> AppError {
    AppError::new(StatusCode::BAD_REQUEST, ErrorCode::Dispatch, message)
}

fn validate_reviewer(context: &Value, provider: Option<&str>) -> AppResult<()> {
    let (Some(from), Some(target)) = (
        context["from_provider"].as_str(),
        context["target_provider"].as_str(),
    ) else {
        return Ok(());
    };
    let raw = provider.ok_or_else(|| {
        invalid_verdict("provider field is required for counter-model review verdicts")
    })?;
    let submitter = ProviderKind::from_str(raw).ok_or_else(|| invalid_verdict(format!(
        "unknown provider '{raw}' — expected a supported provider like 'claude', 'codex', or 'antigravity'"
    )))?;
    if ProviderKind::from_str(from).as_ref() == Some(&submitter) {
        return Err(invalid_verdict(format!(
            "self-review rejected: submitting provider '{}' matches implementing provider",
            submitter.as_str()
        )));
    }
    if ProviderKind::from_str(target).is_some_and(|expected| expected != submitter) {
        return Err(invalid_verdict(format!(
            "provider mismatch: expected '{target}' but got '{}'",
            submitter.as_str()
        )));
    }
    Ok(())
}

fn request_suppresses_followup_outbox(marker: Option<Extension<Preflight>>) -> bool {
    marker.is_some()
}

/// Write a review-passed marker file for the reviewed commit.
/// `deploy-release.sh` checks this before allowing release deploy.
///
/// When `reviewed_commit` is provided, stamp that exact commit (the one that
/// was actually reviewed). Falls back to current HEAD for backwards compat.
/// Returns `Err` when HOME directory cannot be resolved (environment
/// misconfiguration) or when the resolved commit is not a valid SHA (#3863).
/// Git or filesystem failures are logged but not fatal — the marker is
/// best-effort when commit is not explicitly provided.
fn stamp_review_passed_marker(reviewed_commit: Option<&str>) -> Result<(), String> {
    let commit = if let Some(c) = reviewed_commit {
        c.to_string()
    } else {
        let repo_dir = crate::services::platform::resolve_repo_dir()
            .ok_or_else(|| "Cannot resolve repo dir; set AGENTDESK_REPO_DIR".to_string())?;
        match crate::services::platform::git_head_commit(&repo_dir) {
            Some(c) => c,
            None => {
                tracing::warn!(
                    "stamp_review_passed_marker: git rev-parse HEAD failed, skipping marker"
                );
                return Ok(());
            }
        }
    };
    // #3863: defense-in-depth — never let a non-SHA value reach `Path::join`,
    // regardless of whether it came from the request body, the stored
    // dispatch context, or `git rev-parse HEAD`.
    if !is_valid_commit_sha(&commit) {
        return Err(format!(
            "refusing to stamp review marker for non-SHA commit (must match ^[0-9a-f]{{7,64}}$)"
        ));
    }
    let root = crate::config::runtime_root().ok_or_else(|| {
        "runtime root not found; set AGENTDESK_ROOT_DIR or ensure HOME exists".to_string()
    })?;
    let dir = root.join("runtime").join("review_passed");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("stamp_review_passed_marker: failed to create dir: {e}");
    }
    if let Err(e) = std::fs::write(dir.join(&commit), "") {
        tracing::warn!("stamp_review_passed_marker: failed to write marker: {e}");
    }
    Ok(())
}

fn normalize_review_notes(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_lowercase()
}

fn review_dispatch_allows_late_failed_verdict(dispatch: &serde_json::Value) -> bool {
    if dispatch.get("status").and_then(|value| value.as_str()) != Some("failed") {
        return false;
    }
    if dispatch
        .get("dispatch_type")
        .and_then(|value| value.as_str())
        != Some("review")
    {
        return false;
    }

    let Some(result) = dispatch.get("result") else {
        return false;
    };
    matches!(
        result.get("failure_kind").and_then(|value| value.as_str()),
        Some("stuck_at_ready" | "tmux_session_died")
    )
}

fn review_state_sync_pg_first(state: &AppState, payload: &serde_json::Value) -> String {
    crate::engine::ops::review_state_sync_with_backends(state.pg_pool_ref(), &payload.to_string())
}

#[allow(clippy::type_complexity)]
async fn enforce_session_reset_dilemma_fallback(
    state: &AppState,
    card_id: &str,
    verdict: &str,
    new_notes: Option<&str>,
) {
    if !matches!(verdict, "improve" | "reject" | "rework") {
        return;
    }

    let Some(new_notes) = new_notes
        .map(normalize_review_notes)
        .filter(|notes| !notes.is_empty())
    else {
        return;
    };

    let snapshot: Option<(String, Option<String>, Option<String>, i64, Option<i64>)> =
        if let Some(pool) = state.pg_pool_ref() {
            sqlx::query_as::<_, (String, Option<String>, Option<String>, i64, Option<i64>)>(
                "SELECT c.status,
                        c.review_status,
                        c.review_notes,
                        COALESCE(c.review_round, 0)::BIGINT,
                        rs.session_reset_round::BIGINT
                 FROM kanban_cards c
                 LEFT JOIN card_review_state rs ON rs.card_id = c.id
                 WHERE c.id = $1",
            )
            .bind(card_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
        } else {
            None
        };

    let Some((card_status, review_status, previous_notes, current_round, session_reset_round)) =
        snapshot
    else {
        return;
    };

    if card_status != "review" || review_status.as_deref() != Some("reviewing") || current_round < 2
    {
        return;
    }

    let Some(reset_round) = session_reset_round else {
        return;
    };

    let Some(previous_notes) = previous_notes
        .as_deref()
        .map(normalize_review_notes)
        .filter(|notes| !notes.is_empty())
    else {
        return;
    };

    if previous_notes != new_notes {
        return;
    }

    let blocked_reason = format!(
        "세션 리셋 후에도 동일 finding 반복 (R{}→R{}) — PM 판단 필요",
        reset_round, current_round
    );

    let Some(pool) = state.pg_pool_ref() else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE kanban_cards
         SET review_status = 'dilemma_pending',
             blocked_reason = $1,
             suggestion_pending_at = NULL,
             awaiting_dod_at = NULL,
             updated_at = NOW()
         WHERE id = $2",
    )
    .bind(&blocked_reason)
    .bind(card_id)
    .execute(pool)
    .await;

    let payload = serde_json::json!({
        "card_id": card_id,
        "state": "dilemma_pending",
        "last_verdict": verdict,
        "session_reset_round": reset_round,
    });
    let _ = review_state_sync_pg_first(state, &payload);
}

async fn emit_card_updated(state: &AppState, card_id: &str) {
    if let Some(pool) = state.pg_pool_ref() {
        match super::super::kanban::load_card_json_pg(pool, card_id).await {
            Ok(Some(card)) => {
                crate::eventbus::emit_event(&state.broadcast_tx, "kanban_card_updated", card);
                return;
            }
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(
                    card_id,
                    %error,
                    "[review-verdict] failed to load postgres card for kanban_card_updated emit"
                );
                return;
            }
        }
    }
}

/// POST /api/reviews/verdict
pub async fn submit_verdict(
    State(state): State<AppState>,
    marker: Option<Extension<Preflight>>,
    Json(body): Json<SubmitVerdictBody>,
) -> AppResult<respond::Reply> {
    // #116: accept removed — it's a review-decision action, not a counter-model verdict.
    let valid_verdicts = ["pass", "improve", "reject", "rework", "approved"];
    if !valid_verdicts.contains(&body.overall.as_str()) {
        return Err(invalid_verdict(format!(
            "overall must be one of: {}",
            valid_verdicts.join(", ")
        )));
    }

    let not_found = || {
        verdict_error(
            StatusCode::NOT_FOUND,
            json!({"error": "dispatch not found"}),
        )
    };
    let load_dispatch =
        || crate::dispatch::load_dispatch_row_with_backends(state.pg_pool_ref(), &body.dispatch_id);
    let dispatch = load_dispatch()
        .map_err(|error| {
            verdict_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"error": format!("load dispatch: {error}")}),
            )
        })?
        .ok_or_else(not_found)?;
    let dtype = dispatch["dispatch_type"].as_str().ok_or_else(not_found)?;
    if dtype != "review" {
        return Err(invalid_verdict(format!(
            "review-verdict only accepts 'review' dispatches, got '{dtype}'"
        )));
    }

    let context = &dispatch["context"];
    validate_reviewer(context, body.provider.as_deref())?;
    let effective_commit = context["reviewed_commit"].as_str();
    if let Some(submitted) = body.commit.as_deref() {
        if !is_valid_commit_sha(submitted) {
            return Err(invalid_verdict(
                "commit must be a lowercase git SHA matching ^[0-9a-f]{7,64}$",
            ));
        }
        if let Some(stored) = effective_commit
            && submitted != stored
        {
            return Err(invalid_verdict(format!(
                "commit mismatch: submitted {submitted} but dispatch was created for {stored}"
            )));
        }
    }

    // Build result JSON
    let result_json = json!({
        "verdict": body.overall,
        "items": body.items.as_ref().map(|items| {
            items.iter().map(|it| json!({
                "category": it.category,
                "summary": it.summary,
            })).collect::<Vec<_>>()
        }).unwrap_or_default(),
        "notes": body.notes,
        "feedback": body.feedback,
    });

    // #143: Mark dispatch completed via shared helper (DB-only, no OnDispatchCompleted).
    // Cancelled dispatches must NOT be promoted to completed (review loop guard #80).
    // #2765: A watcher can mark a review dispatch failed as stuck_at_ready
    // seconds before the agent submits the final verdict. Accept that narrow
    // failed state so the late verdict is not orphaned.
    let allowed_from = if review_dispatch_allows_late_failed_verdict(&dispatch) {
        &["pending", "dispatched", "failed"][..]
    } else {
        &["pending", "dispatched"][..]
    };
    let updated = crate::dispatch::set_dispatch_status_with_backends(
        state.pg_pool_ref(),
        &body.dispatch_id,
        "completed",
        Some(&result_json),
        "mark_dispatch_completed",
        Some(allowed_from),
        true,
    )
    .map_err(|e| {
        verdict_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": format!("update dispatch: {e}")}),
        )
    })?;

    let reload_field = |field: &str| {
        load_dispatch()
            .ok()
            .flatten()
            .and_then(|row| row[field].as_str().map(str::to_owned))
    };
    if updated == 0 {
        let current_status = reload_field("status");
        let msg = match current_status.as_deref() {
            Some("cancelled") => "dispatch was cancelled (card may have been dismissed)",
            Some("completed") => "dispatch already completed",
            Some("failed") => "dispatch already failed",
            _ => "dispatch not found",
        };
        return Err(verdict_error(StatusCode::CONFLICT, json!({"error": msg})));
    }

    // Find associated card
    let card_id = reload_field("kanban_card_id");

    if body.overall == "pass" || body.overall == "approved" {
        if let Err(e) = stamp_review_passed_marker(effective_commit) {
            // Roll back the dispatch status since we can't complete the pass flow
            let _ = crate::dispatch::set_dispatch_status_with_backends(
                state.pg_pool_ref(),
                &body.dispatch_id,
                "dispatched",
                None,
                "review_verdict_marker_rollback",
                Some(&["completed"]),
                false,
            );
            return Ok(respond::fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to write release marker: {e}"),
            ));
        }
    }

    if let Some(ref cid) = card_id {
        enforce_session_reset_dilemma_fallback(
            &state,
            cid,
            &body.overall,
            body.notes.as_deref().or(body.feedback.as_deref()),
        )
        .await;

        if let Some(pool) = state.pg_pool_ref()
            && !request_suppresses_followup_outbox(marker)
        {
            if let Err(error) = crate::services::dispatches_followup::queue_dispatch_followup_pg(
                pool,
                &body.dispatch_id,
            )
            .await
            {
                tracing::warn!(
                    dispatch_id = %body.dispatch_id,
                    "failed to enqueue review followup: {error}"
                );
            }
        }
    }

    // #119: TN is recorded when a pass-reviewed card reaches done (see kanban.rs
    // record_true_negative_if_pass). FN (false_negative = pass but post-pass bug found)
    // requires an external bug-report signal that does not yet exist in the system.

    // Emit kanban_card_updated for real-time dashboard
    if let Some(ref cid) = card_id {
        emit_card_updated(&state, cid).await;
    }

    Ok(respond::ok(json!({
        "ok": true,
        "dispatch_id": body.dispatch_id,
        "overall": body.overall,
        "card_id": card_id,
    })))
}

#[cfg(test)]
mod commit_validation_tests {
    use super::stamp_review_passed_marker;

    #[tokio::test]
    async fn only_the_internal_verdict_request_marker_suppresses_followup() {
        use axum::{Extension, extract::FromRequestParts, http::Request};
        async fn suppressed(request: Request<()>) -> bool {
            let (mut parts, _) = request.into_parts();
            let marker = Option::<Extension<super::Preflight>>::from_request_parts(&mut parts, &())
                .await
                .unwrap();
            super::request_suppresses_followup_outbox(marker)
        }
        for value in ["1", "true", "yes", " "] {
            let request = Request::builder()
                .header("x-agentdesk-preflight-suppress-followup-outbox", value)
                .body(())
                .unwrap();
            assert!(!suppressed(request).await);
        }
        assert!(!suppressed(Request::new(())).await);
        let preflight = Request::builder()
            .extension(super::preflight())
            .body(())
            .unwrap();
        assert!(suppressed(preflight).await);
        assert!(!suppressed(Request::new(())).await);
    }

    #[test]
    fn stamp_marker_refuses_non_sha_commit() {
        // Defense-in-depth: even if a bad value bypasses the route guard, the
        // stamping helper must never hand it to `Path::join`.
        let err = stamp_review_passed_marker(Some("../../etc/x"))
            .expect_err("non-SHA commit must be rejected");
        assert!(err.contains("non-SHA"), "unexpected error: {err}");

        let err = stamp_review_passed_marker(Some("/etc/passwd"))
            .expect_err("absolute path must be rejected");
        assert!(err.contains("non-SHA"), "unexpected error: {err}");
    }
}
