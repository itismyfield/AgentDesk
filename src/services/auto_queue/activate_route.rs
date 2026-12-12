use super::*;
use crate::services::discord::health::health_port::ManagedResetPort;

/// POST /api/queue/dispatch-next (formerly /api/queue/activate, removed in #1064)
/// Dispatches the next pending entry in the active run.
pub async fn activate<R: ManagedResetPort>(
    State(state): State<AppState<R>>,
    Json(body): Json<ActivateBody>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(auto_queue_tuple_error(pg_unavailable_response()));
    };
    let deps = AutoQueueActivateDeps::from_state(&state);
    let body = match activate_preflight_with_pg(pool, body).await {
        ActivatePgPreflight::Return(response) => return Ok(response),
        ActivatePgPreflight::Continue(body) => body,
    };

    activate_with_deps_pg(&deps, body).await
}
