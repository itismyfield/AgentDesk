//! Session identity evidence without stale cleanup, liveness probes, or events.

use super::AppState;
use crate::{
    db::session_evidence::SessionEvidence,
    error::{AppError, AppResult, ErrorCode},
};
use axum::{
    Json,
    extract::{Path, State},
};

macro_rules! __adk_probe_item_13_1 {
    ($__vis0:vis) => {
$__vis0 async fn get(
    State(state): State<AppState>,
    Path(identifier): Path<String>,
) -> AppResult<Json<SessionEvidence>> {
    let pool = state
        .pg_pool_ref()
        .ok_or_else(|| AppError::internal("postgres required"))?;
    let mut evidence = crate::services::agent_channels::session_evidence::load_session_evidence_pg(
        pool,
        &identifier,
    )
    .await
    .map_err(|error| {
        AppError::internal(format!("query: {error}")).with_code(ErrorCode::Database)
    })?;
    match evidence.len() {
        0 => Err(AppError::not_found("session evidence binding not found")),
        1 => Ok(Json(evidence.remove(0))),
        _ => Err(AppError::conflict("session evidence binding is ambiguous")),
    }
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_13_1!(pub(crate));
#[cfg(feature = "test-support")]
__adk_probe_item_13_1!(pub);

#[cfg(all(test, unix))]
#[path = "session_evidence_tests.rs"]
mod tests;
