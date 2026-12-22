use axum::{Json, extract::State, http::StatusCode};
use chrono::Utc;
use serde_json::Value;

use crate::services::provider_cli::registry::{
    load_migration_state, load_registry, load_smoke_result,
};
use crate::services::provider_cli::{
    MigrationDiagnostics, ProviderCliStatusResponse, ProviderDiagnostics,
    migration_state_wire_value,
};

use super::AppState;
use crate::error::{AppError, AppResult, ErrorCode};

const ALL_PROVIDERS: &[&str] = &["codex", "claude"];

/// GET /api/provider-cli — current registry channels + migration states.
pub async fn get_provider_cli_status(
    State(_state): State<AppState>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let root = runtime_root()?;

    let registry = load_registry(&root)
        .map_err(|e| AppError::internal(format!("load registry: {e}")))?
        .unwrap_or_default();

    let providers: Vec<ProviderDiagnostics> = ALL_PROVIDERS
        .iter()
        .map(|provider| {
            let channels = registry.providers.get(*provider);
            ProviderDiagnostics {
                provider: provider.to_string(),
                current: channels.and_then(|c| c.current.clone()),
                candidate: channels.and_then(|c| c.candidate.clone()),
                previous: channels.and_then(|c| c.previous.clone()),
                smoke_current: load_smoke_result(&root, provider, "current").ok().flatten(),
                smoke_candidate: load_smoke_result(&root, provider, "candidate")
                    .ok()
                    .flatten(),
                evidence: Default::default(),
            }
        })
        .collect();

    let mut migrations = Vec::new();
    for provider in ALL_PROVIDERS {
        if let Ok(Some(ms)) = load_migration_state(&root, provider) {
            migrations.push(MigrationDiagnostics {
                provider: provider.to_string(),
                state: migration_state_wire_value(&ms.state),
                canary_agent_id: ms.selected_agent_id.clone(),
                started_at: Some(ms.started_at),
                updated_at: Some(ms.updated_at),
                history_len: ms.history.len(),
            });
        }
    }

    let response = ProviderCliStatusResponse {
        catalog: crate::services::provider::public_provider_catalog(),
        providers,
        migrations,
        generated_at: Utc::now(),
    };
    let value = serde_json::to_value(&response)
        .map_err(|e| AppError::internal(format!("serialize: {e}")))?;
    Ok((StatusCode::OK, Json(value)))
}

fn runtime_root() -> AppResult<std::path::PathBuf> {
    crate::config::runtime_root().ok_or_else(|| {
        AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "runtime root not configured",
        )
    })
}
