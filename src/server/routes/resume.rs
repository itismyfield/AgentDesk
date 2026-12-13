use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, respond};
use crate::error::{AppError, AppResult, ErrorCode};
use dispatch_result::{Dispatch, on_pg};

mod dispatch_result;

#[derive(Debug)]
struct ResumeCardSnapshot {
    status: String,
    review_status: Option<String>,
    latest_dispatch_id: Option<String>,
    assigned_agent_id: Option<String>,
    title: String,
    blocked_reason: Option<String>,
    repo_id: Option<String>,
}

fn required_pg_pool(state: &AppState) -> Result<&sqlx::PgPool, String> {
    state
        .pg_pool_ref()
        .ok_or_else(|| respond::POOL_UNAVAILABLE.to_string())
}

fn transition_status_pg(
    state: &AppState,
    card_id: &str,
    new_status: &str,
    source: &str,
) -> Result<(), String> {
    let pool = required_pg_pool(state)?;
    let engine = state.engine.clone();
    let card_id = card_id.to_string();
    let new_status = new_status.to_string();
    let source = source.to_string();
    on_pg(pool, move |bridge_pool| async move {
        crate::kanban::transition_status_with_opts_pg_only(
            &bridge_pool,
            &engine,
            &card_id,
            &new_status,
            &source,
            crate::engine::transition::ForceIntent::OperatorOverride,
        )
        .await
        .map(|_| ())
        .map_err(|error| format!("{error}"))
    })
}

fn resolve_resume_card_id_pg_first(
    state: &AppState,
    raw_id: &str,
) -> Result<Option<String>, String> {
    if !raw_id.chars().all(|c| c.is_ascii_digit()) {
        return Ok(Some(raw_id.to_string()));
    }

    let issue_num: i64 = raw_id.parse().unwrap_or(0);
    let pool = required_pg_pool(state)?;
    on_pg(pool, move |bridge_pool| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT id
                 FROM kanban_cards
                 WHERE github_issue_number = $1
                 ORDER BY updated_at DESC
                 LIMIT 1",
        )
        .bind(issue_num)
        .fetch_optional(&bridge_pool)
        .await
        .map_err(|error| format!("lookup postgres card for issue #{issue_num}: {error}"))
    })
}

fn load_resume_card_snapshot_pg_first(
    state: &AppState,
    card_id: &str,
) -> Result<Option<ResumeCardSnapshot>, String> {
    let pool = required_pg_pool(state)?;
    let card_id_owned = card_id.to_string();
    on_pg(pool, move |bridge_pool| async move {
        let row = sqlx::query_as(
            "SELECT
                    status,
                    review_status,
                    latest_dispatch_id,
                    assigned_agent_id,
                    title,
                    blocked_reason,
                    repo_id
                 FROM kanban_cards
                 WHERE id = $1",
        )
        .bind(&card_id_owned)
        .fetch_optional(&bridge_pool)
        .await
        .map_err(|error| format!("load postgres resume card {card_id_owned}: {error}"))?;

        Ok(row.map(
            |(
                status,
                review_status,
                latest_dispatch_id,
                assigned_agent_id,
                title,
                blocked_reason,
                repo_id,
            )| ResumeCardSnapshot {
                status,
                review_status,
                latest_dispatch_id,
                assigned_agent_id,
                title,
                blocked_reason,
                repo_id,
            },
        ))
    })
}

fn resolve_effective_pipeline_pg_first(
    state: &AppState,
    card: &ResumeCardSnapshot,
) -> Result<crate::pipeline::PipelineConfig, String> {
    crate::pipeline::ensure_loaded();

    let pool = required_pg_pool(state)?;
    let repo_id_owned = card.repo_id.clone();
    let agent_id_owned = card.assigned_agent_id.clone();
    on_pg(pool, move |bridge_pool| async move {
        Ok(crate::pipeline::resolve_for_card_pg(
            &bridge_pool,
            repo_id_owned.as_deref(),
            agent_id_owned.as_deref(),
        )
        .await)
    })
}

fn load_active_dispatch_pg_first(
    state: &AppState,
    card_id: &str,
) -> Result<Option<(String, String)>, String> {
    let pool = required_pg_pool(state)?;
    let card_id_owned = card_id.to_string();
    on_pg(pool, move |bridge_pool| async move {
        sqlx::query_as::<_, (String, String)>(
            "SELECT id, status
                 FROM task_dispatches
                 WHERE kanban_card_id = $1 AND status IN ('pending', 'dispatched')
                 LIMIT 1",
        )
        .bind(&card_id_owned)
        .fetch_optional(&bridge_pool)
        .await
        .map_err(|error| format!("load postgres active dispatch for {card_id_owned}: {error}"))
    })
}

#[derive(Debug, Deserialize)]
pub struct ResumeCardBody {
    /// If true, bypass pipeline gates (force transition)
    pub force: Option<bool>,
    /// Audit log reason
    pub reason: Option<String>,
}

/// POST /api/kanban-cards/:id/resume
///
/// Analyze the card's current state and latest dispatch history, then
/// automatically create the appropriate next dispatch to move the pipeline forward.
/// The `id` path parameter can be a card UUID or a GitHub issue number.
pub async fn resume_card(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<ResumeCardBody>,
) -> AppResult<respond::Reply> {
    let force = body.force.unwrap_or(false);
    let reason = body.reason.as_deref().unwrap_or("manual resume");
    let id = resolve_resume_card_id_pg_first(&state, &id)?
        .ok_or_else(|| AppError::not_found(format!("no card found for issue #{id}")))?;
    let card = load_resume_card_snapshot_pg_first(&state, &id)?
        .ok_or_else(|| AppError::not_found("card not found"))?;
    let effective = resolve_effective_pipeline_pg_first(&state, &card)?;
    if effective.is_terminal(&card.status) {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({"error": "cannot resume terminal card", "status": card.status})),
        ));
    }
    if !force && let Some((active_id, active_status)) = load_active_dispatch_pg_first(&state, &id)?
    {
        return Ok(respond::ok(json!({
            "action": "noop",
            "message": "card already has active dispatch",
            "dispatch_id": active_id,
            "dispatch_status": active_status,
        })));
    }
    let agent_id = card.assigned_agent_id.as_deref().unwrap_or_default();
    if agent_id.is_empty() {
        return Err(AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Validation,
            "card has no assigned agent — cannot create dispatch",
        ));
    }

    let action = Resume {
        state: &state,
        id: &id,
        card: &card,
        agent_id,
        force,
    }
    .execute(reason)?;
    let pool = required_pg_pool(&state)?;
    let card = super::kanban::load_card_json_pg(pool, &id)
        .await?
        .ok_or_else(|| AppError::not_found("card not found after resume"))?;
    crate::eventbus::emit_event(&state.broadcast_tx, "kanban_card_updated", card.clone());
    Ok(respond::ok(json!({"card": card, "action": action})))
}

type Action = Result<Value, String>;

struct Resume<'a> {
    state: &'a AppState,
    id: &'a str,
    card: &'a ResumeCardSnapshot,
    agent_id: &'a str,
    force: bool,
}

impl Resume<'_> {
    fn execute(&self, reason: &str) -> Action {
        let (state, id) = (self.state, self.id);
        let status = self.card.status.as_str();
        write_audit_log(state, id, status, reason);

        match status {
            "requested" | "in_progress"
                if crate::manual_intervention::requires_manual_intervention(
                    self.card.review_status.as_deref(),
                    self.card.blocked_reason.as_deref(),
                ) =>
            {
                self.require_force(&format!("{status} manual intervention"))?;
                self.cancel_and_clear_markers()?;
                if status == "requested" {
                    return self.implementation(
                        "requested_manual_intervention",
                        "resume_requested_manual_intervention",
                    );
                }
                transition_status_pg(
                    state,
                    id,
                    "requested",
                    "resume_from_in_progress_manual_intervention",
                )
                .map_err(|e| {
                    format!("transition from in_progress manual intervention failed: {e}")
                })?;
                self.implementation(
                    "in_progress_manual_intervention",
                    "resume_in_progress_manual_intervention",
                )
            }
            "requested" | "backlog" | "ready" => {
                if status == "requested" {
                    cancel_and_clear(state, id)?;
                }
                self.implementation(status, "new_implementation_dispatch")
            }
            "in_progress" => {
                match get_dispatch_status(state, &self.card.latest_dispatch_id).as_deref() {
                    Some("completed" | "failed" | "cancelled") | None => {
                        transition_status_pg(state, id, "review", "resume")
                            .map_err(|e| format!("transition to review failed: {e}"))?;
                        Ok(json!({
                            "type": "transition_to_review",
                            "from_status": "in_progress",
                            "message": "OnReviewEnter hook will create review dispatch",
                        }))
                    }
                    Some(s) => Err(format!(
                        "in_progress card has dispatch in '{s}' status — not stuck"
                    )),
                }
            }
            "review" => self.review(),
            "pending_decision" => self.pending_decision(),
            "blocked" => {
                self.require_force(status)?;
                self.cancel_and_clear_markers()?;
                transition_status_pg(state, id, "requested", "resume_from_blocked")
                    .map_err(|e| format!("transition from blocked failed: {e}"))?;
                self.dispatch(
                    Dispatch::Implementation,
                    json!({"resume": true, "resumed_from": "blocked"}),
                    json!({"type": "resume_from_blocked"}),
                )
            }
            other => Err(format!("unsupported resume from status '{other}'")),
        }
    }

    fn review(&self) -> Action {
        let (state, id) = (self.state, self.id);
        match self.card.review_status.as_deref() {
            Some("reviewing") | None => {
                cancel_and_clear(state, id)?;
                sync_review_state(state, id, Some("reviewing"))?;
                self.dispatch(
                    Dispatch::Review,
                    json!({"resume": true, "resumed_from": "review_reviewing"}),
                    json!({"type": "new_review_dispatch"}),
                )
            }
            Some("suggestion_pending") => {
                cancel_and_clear(state, id)?;
                let card = load_resume_card_snapshot_pg_first(state, id)?
                    .ok_or_else(|| format!("card not found: {id}"))?;
                let effective = resolve_effective_pipeline_pg_first(state, &card)?;
                let target = rework_target(&effective, &card.status);
                transition_status_pg(state, id, &target, "resume_auto_accept")
                    .map_err(|e| format!("transition to rework target failed: {e}"))?;
                sync_review_state(state, id, Some("rework_pending"))?;
                self.dispatch(
                    Dispatch::Rework,
                    json!({
                        "resume": true, "resumed_from": "suggestion_pending", "auto_accept": true
                    }),
                    json!({"type": "auto_accept_rework", "from_review_status": "suggestion_pending"}),
                )
            }
            Some("rework_pending") => {
                let status = get_dispatch_status(state, &self.card.latest_dispatch_id);
                if matches!(status.as_deref(), Some("pending" | "dispatched")) && !self.force {
                    return Err(
                        "rework dispatch may still be active — use force=true to override"
                            .to_string(),
                    );
                }
                cancel_and_clear(state, id)?;
                self.dispatch(
                    Dispatch::Rework,
                    json!({"resume": true, "resumed_from": "rework_pending"}),
                    json!({"type": "new_rework_dispatch", "from_review_status": "rework_pending"}),
                )
            }
            Some("dilemma_pending") => self.dilemma_pending(),
            Some(rs) => Err(format!(
                "review sub-state '{rs}' is not resumable via /resume"
            )),
        }
    }

    fn require_force(&self, label: &str) -> Result<(), String> {
        if !self.force {
            return Err(format!("{label} requires force=true to resume"));
        }
        Ok(())
    }

    fn cancel_and_clear_markers(&self) -> Result<(), String> {
        cancel_and_clear(self.state, self.id)?;
        clear_manual_intervention_markers(self.state, self.id)
    }

    fn begin_decision(&self, label: &str) -> Result<Option<String>, String> {
        self.require_force(label)?;
        let previous = get_last_terminal_dispatch_type(self.state, self.id);
        self.cancel_and_clear_markers()?;
        Ok(previous)
    }

    fn rework_after_decision(&self, from: &str, source: &str, action: &str) -> Action {
        let target = resolve_rework_resume_target(self.state, self.id)?;
        transition_status_pg(self.state, self.id, &target, source)
            .map_err(|e| format!("transition failed: {e}"))?;
        self.decision_dispatch(
            Dispatch::Rework,
            from,
            Some("rework"),
            json!({"type": action, "rework_target": target}),
        )
    }

    fn dilemma_pending(&self) -> Action {
        let previous = self.begin_decision("review dilemma_pending")?;
        let from = "review_dilemma_pending";
        let source = "resume_from_review_dilemma_pending";
        match previous.as_deref() {
            Some("rework") => self.rework_after_decision(
                from,
                source,
                "resume_rework_from_review_dilemma_pending",
            ),
            Some("review" | "review-decision") => {
                sync_review_state(self.state, self.id, Some("reviewing"))?;
                self.decision_dispatch(
                    Dispatch::Review,
                    from,
                    previous.as_deref(),
                    json!({"type": "resume_review_from_dilemma_pending"}),
                )
            }
            other => {
                transition_status_pg(self.state, self.id, "requested", source)
                    .map_err(|e| format!("transition to requested failed: {e}"))?;
                self.decision_dispatch(
                    Dispatch::Implementation,
                    from,
                    other,
                    json!({"type": source}),
                )
            }
        }
    }

    fn pending_decision(&self) -> Action {
        let from = "pending_decision";
        let source = "resume_from_pending_decision";
        let previous = self.begin_decision(from)?;
        match previous.as_deref() {
            Some("rework") => {
                self.rework_after_decision(from, source, "resume_rework_from_pending_decision")
            }
            Some("review" | "review-decision") => {
                transition_status_pg(self.state, self.id, "review", source)
                    .map_err(|e| format!("transition to review failed: {e}"))?;
                Ok(json!({
                    "type": "transition_to_review",
                    "from_status": from,
                    "previous_dispatch_type": previous,
                    "message": "OnReviewEnter hook will create review dispatch",
                }))
            }
            other => {
                transition_status_pg(self.state, self.id, "requested", source)
                    .map_err(|e| format!("transition from pending_decision failed: {e}"))?;
                self.decision_dispatch(
                    Dispatch::Implementation,
                    from,
                    other,
                    json!({"type": source}),
                )
            }
        }
    }
}

fn rework_target(effective: &crate::pipeline::PipelineConfig, from: &str) -> String {
    effective
        .transitions
        .iter()
        .find(|transition| {
            transition.from == from
                && transition.transition_type == crate::pipeline::TransitionType::Gated
                && transition.gates.iter().any(|gate| gate == "review_rework")
        })
        .map(|transition| transition.to.as_str())
        .or_else(|| effective.dispatchable_states().first().copied())
        .unwrap_or("in_progress")
        .to_owned()
}

// ── Helpers ─────────────────────────────────────────────────────

/// Cancel ALL active dispatches for the card and clear latest_dispatch_id.
/// Matches the card-wide guard in kanban.rs:101-108.
fn cancel_and_clear(state: &AppState, card_id: &str) -> Result<(), String> {
    let pool = required_pg_pool(state)?;
    let card_id_owned = card_id.to_string();
    on_pg(pool, move |bridge_pool| async move {
        let mut tx = bridge_pool.begin().await.map_err(|error| {
            format!("begin postgres resume cleanup tx for {card_id_owned}: {error}")
        })?;

        let active_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id
                 FROM task_dispatches
                 WHERE kanban_card_id = $1
                   AND status IN ('pending', 'dispatched')",
        )
        .bind(&card_id_owned)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| format!("load postgres active dispatches for {card_id_owned}: {error}"))?;

        for dispatch_id in &active_ids {
            crate::dispatch::cancel_dispatch_and_reset_auto_queue_on_pg_tx(
                &mut tx,
                dispatch_id,
                Some("resume"),
            )
            .await?;
        }

        crate::engine::transition_executor_pg::execute_pg_transition_intent(
            &mut tx,
            &crate::engine::transition::TransitionIntent::SetLatestDispatchId {
                card_id: card_id_owned.clone(),
                dispatch_id: None,
            },
        )
        .await?;

        tx.commit().await.map_err(|error| {
            format!("commit postgres resume cleanup for {card_id_owned}: {error}")
        })?;
        Ok(())
    })
}

fn get_last_terminal_dispatch_type(state: &AppState, card_id: &str) -> Option<String> {
    let pool = state.pg_pool_ref()?;
    let card_id_owned = card_id.to_string();
    on_pg(pool, move |bridge_pool| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT dispatch_type
                 FROM task_dispatches
                 WHERE kanban_card_id = $1
                   AND status IN ('completed', 'failed', 'cancelled')
                 ORDER BY updated_at DESC
                 LIMIT 1",
        )
        .bind(&card_id_owned)
        .fetch_optional(&bridge_pool)
        .await
        .map_err(|error| {
            format!("load postgres last terminal dispatch for {card_id_owned}: {error}")
        })
    })
    .ok()
    .flatten()
}

/// Get dispatch status by ID
fn get_dispatch_status(state: &AppState, dispatch_id: &Option<String>) -> Option<String> {
    let did = dispatch_id.as_ref()?;
    let pool = state.pg_pool_ref()?;
    let did_owned = did.to_string();
    on_pg(pool, move |bridge_pool| async move {
        sqlx::query_scalar::<_, String>("SELECT status FROM task_dispatches WHERE id = $1")
            .bind(&did_owned)
            .fetch_optional(&bridge_pool)
            .await
            .map_err(|error| format!("load postgres dispatch status for {did_owned}: {error}"))
    })
    .ok()
    .flatten()
}

/// The `from_status` of the card's latest audit row into `to_status`; retention keeps that row.
pub(crate) async fn prior_status_into_pg(
    pool: &sqlx::PgPool,
    card_id: &str,
    to_status: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT from_status
         FROM kanban_audit_logs
         WHERE card_id = $1 AND to_status = $2
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(card_id)
    .bind(to_status)
    .fetch_optional(pool)
    .await
}

fn resolve_rework_resume_target(state: &AppState, card_id: &str) -> Result<String, String> {
    let pool = required_pg_pool(state)?;
    let card_id_owned = card_id.to_string();
    on_pg(pool, move |bridge_pool| async move {
        let (repo_id, card_agent): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT repo_id, assigned_agent_id
                     FROM kanban_cards
                     WHERE id = $1",
        )
        .bind(&card_id_owned)
        .fetch_optional(&bridge_pool)
        .await
        .map_err(|error| format!("load postgres resume card context for {card_id_owned}: {error}"))?
        .unwrap_or((None, None));

        let prior_status = prior_status_into_pg(&bridge_pool, &card_id_owned, "pending_decision")
            .await
            .map_err(|error| {
                format!("load postgres prior resume status for {card_id_owned}: {error}")
            })?
            .filter(|status| !status.trim().is_empty())
            .unwrap_or_else(|| "review".to_string());

        crate::pipeline::ensure_loaded();
        let effective = crate::pipeline::resolve_for_card_pg(
            &bridge_pool,
            repo_id.as_deref(),
            card_agent.as_deref(),
        )
        .await;

        Ok(rework_target(&effective, &prior_status))
    })
}

fn clear_manual_intervention_markers(state: &AppState, card_id: &str) -> Result<(), String> {
    let pool = required_pg_pool(state)?;
    let card_id_owned = card_id.to_string();
    on_pg(pool, move |bridge_pool| async move {
        sqlx::query(
            "UPDATE kanban_cards
                 SET blocked_reason = NULL, updated_at = NOW()
                 WHERE id = $1",
        )
        .bind(&card_id_owned)
        .execute(&bridge_pool)
        .await
        .map_err(|error| format!("clear postgres blocked_reason for {card_id_owned}: {error}"))?;
        Ok(())
    })?;
    sync_review_state(state, card_id, None)
}

fn sync_review_state(
    state: &AppState,
    card_id: &str,
    review_status: Option<&str>,
) -> Result<(), String> {
    let pool = required_pg_pool(state)?;
    let card_id_owned = card_id.to_string();
    let review_status_owned = review_status.map(ToString::to_string);
    let review_state_owned = review_status.unwrap_or("idle").to_string();
    on_pg(pool, move |bridge_pool| async move {
        let mut tx = bridge_pool.begin().await.map_err(|error| {
            format!("begin postgres review state sync for {card_id_owned}: {error}")
        })?;

        crate::engine::transition_executor_pg::execute_pg_transition_intent(
            &mut tx,
            &crate::engine::transition::TransitionIntent::SetReviewStatus {
                card_id: card_id_owned.clone(),
                review_status: review_status_owned,
            },
        )
        .await?;
        crate::engine::transition_executor_pg::execute_pg_transition_intent(
            &mut tx,
            &crate::engine::transition::TransitionIntent::SyncReviewState {
                card_id: card_id_owned.clone(),
                state: review_state_owned,
            },
        )
        .await?;

        tx.commit().await.map_err(|error| {
            format!("commit postgres review state sync for {card_id_owned}: {error}")
        })?;
        Ok(())
    })
}

/// Write audit log entry for resume action
fn write_audit_log(state: &AppState, card_id: &str, from_status: &str, reason: &str) {
    if let Some(pool) = state.pg_pool_ref() {
        let card_id_owned = card_id.to_string();
        let from_status_owned = from_status.to_string();
        let reason_owned = reason.to_string();
        let _ = on_pg(pool, move |bridge_pool| async move {
            sqlx::query(
                "INSERT INTO kanban_audit_logs (
                        card_id, from_status, to_status, source, result
                     ) VALUES ($1, $2, $2, 'resume', $3)",
            )
            .bind(&card_id_owned)
            .bind(&from_status_owned)
            .bind(&reason_owned)
            .execute(&bridge_pool)
            .await
            .map_err(|error| {
                format!("insert postgres resume audit for {card_id_owned}: {error}")
            })?;
            Ok(())
        });
    }
}
