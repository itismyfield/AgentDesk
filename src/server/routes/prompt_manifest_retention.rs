//! `GET /api/prompt-manifest/retention`: storage cost of the prompt manifest tables plus the
//! boot-time retention policy snapshot. Byte totals count UTF-8 bytes, not characters.

use axum::{extract::State, http::StatusCode};
use serde_json::json;

use super::AppState;
use super::respond::{Reply, error, ok, pool_unavailable};

/// GET /api/prompt-manifest/retention
pub async fn get_retention_status(State(state): State<AppState>) -> Reply {
    let Some(pool) = state.pg_pool_ref() else {
        return pool_unavailable();
    };
    let config = state.config.prompt_manifest_retention.clone();
    match crate::db::prompt_manifests::manifest_storage_stats(pool, &config).await {
        Ok(stats) => ok(serde_json::to_value(stats).unwrap_or_else(|_| json!({}))),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("manifest_storage_stats failed: {e}"),
        ),
    }
}
