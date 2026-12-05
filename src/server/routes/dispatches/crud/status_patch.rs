use axum::{Json, http::StatusCode};
use sqlx::PgPool;

use super::{
    AppState, DISPATCH_COMPLETION_SOURCE_STATUSES, DispatchRouteResponse, UpdateDispatchBody,
    dispatch_status_conflict, internal_error,
};
use crate::{dispatch::query_dispatch_row_pg, eventbus::BroadcastTx};

type PatchResponse = (StatusCode, Json<DispatchRouteResponse>);

pub(super) async fn update_status(
    state: &AppState,
    pool: &PgPool,
    id: &str,
    status: &str,
    body: &UpdateDispatchBody,
) -> PatchResponse {
    let allowed_from: Vec<_> = match &body.allowed_from {
        Some(statuses) => statuses.iter().map(String::as_str).collect(),
        None => DISPATCH_COMPLETION_SOURCE_STATUSES
            .iter()
            .copied()
            .filter(|&source| source != status)
            .collect(),
    };
    match crate::dispatch::set_dispatch_status_on_pg_async(
        pool,
        id,
        status,
        body.result.as_ref(),
        "api_update_dispatch",
        Some(&allowed_from),
        false,
    )
    .await
    {
        Ok(0) if body.allowed_from.is_none() => default_status_unchanged(pool, id, status).await,
        Ok(0) => {
            let Ok(dispatch) = query_dispatch_row_pg(pool, id).await else {
                return dispatch_not_found();
            };
            let current_status = dispatch["status"].as_str().unwrap_or_default();
            dispatch_status_conflict(
                id,
                format!(
                    "dispatch {id} is in status '{current_status}' which is not in allowed_from {allowed_from:?}"
                ),
            )
        }
        Ok(_) => dispatch_response(pool, id, Some(&state.broadcast_tx)).await,
        Err(error) => internal_error(error.to_string()),
    }
}

async fn default_status_unchanged(pool: &PgPool, id: &str, status: &str) -> PatchResponse {
    let row = sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
        "SELECT COALESCE(d.status, ''), d.kanban_card_id, c.latest_dispatch_id
         FROM task_dispatches d LEFT JOIN kanban_cards c ON c.id = d.kanban_card_id
         WHERE d.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await;
    let (current_status, card_id, current_dispatch_id) = match row {
        Ok(Some(row)) => row,
        Ok(None) => return dispatch_not_found(),
        Err(error) => return internal_error(error.to_string()),
    };
    let reason = match current_status.as_str() {
        current if current == status => "same_status",
        "completed" | "failed" | "cancelled" => "terminal_status",
        _ => "source_status_changed_or_ineligible",
    };
    tracing::info!(
        dispatch_id = id,
        ?card_id,
        ?current_dispatch_id,
        reason,
        "Skipped dispatch status PATCH"
    );
    if current_status == status {
        return dispatch_response(pool, id, None).await;
    }
    dispatch_status_conflict(
        id,
        format!(
            "dispatch {id} is in status '{current_status}' and cannot be updated to '{status}'"
        ),
    )
}

pub(super) fn dispatch_not_found() -> PatchResponse {
    (
        StatusCode::NOT_FOUND,
        Json(DispatchRouteResponse::error("dispatch not found")),
    )
}

pub(super) async fn dispatch_response(
    pool: &PgPool,
    id: &str,
    broadcast_tx: Option<&BroadcastTx>,
) -> PatchResponse {
    let dispatch = match query_dispatch_row_pg(pool, id).await {
        Ok(dispatch) => dispatch,
        Err(error) => return internal_error(error.to_string()),
    };
    if let Some(tx) = broadcast_tx {
        crate::eventbus::emit_event(tx, "task_dispatch_updated", dispatch.clone());
    }
    (
        StatusCode::OK,
        Json(DispatchRouteResponse::dispatch(dispatch)),
    )
}
