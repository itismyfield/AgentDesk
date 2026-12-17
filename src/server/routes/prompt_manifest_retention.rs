//! `GET /api/prompt-manifest/retention`: storage cost of the prompt manifest tables plus the
//! boot-time retention policy snapshot. Byte totals count UTF-8 bytes, not characters.

use crate::db::prompt_manifests::PromptManifestStorageStats;
use axum::Json;
use axum::{extract::State, http::StatusCode};

use super::AppState;
use super::respond::{Reply, error, pool_unavailable};

/// GET /api/prompt-manifest/retention
pub async fn get_retention_status(
    State(state): State<AppState>,
) -> Result<Json<PromptManifestStorageStats>, Reply> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(pool_unavailable());
    };
    let config = state.config.prompt_manifest_retention.clone();
    crate::db::prompt_manifests::manifest_storage_stats(pool, &config)
        .await
        .map(Json)
        .map_err(|e| {
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("manifest_storage_stats failed: {e}"),
            )
        })
}
