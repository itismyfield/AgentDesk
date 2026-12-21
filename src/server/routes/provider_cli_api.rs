use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::services::provider_cli::orchestration::{
    PromoteMigrationError, PromotePolicy, clear_provider_channel_overrides,
    promote_provider_migration, rollback_registry_previous,
};
use crate::services::provider_cli::registry::MigrationState;
use crate::services::provider_cli::registry::{
    load_migration_state, load_registry, load_smoke_result, save_migration_state,
};
use crate::services::provider_cli::upgrade::transition;
use crate::services::provider_cli::{
    MigrationDiagnostics, ProviderCliActionRequest, ProviderCliStatusResponse, ProviderDiagnostics,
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

/// PATCH /api/provider-cli/{provider} — apply action to migration state.
///
/// Accepted actions: "confirm_promote", "rollback", "rollback_to_previous".
pub async fn patch_provider_cli(
    State(_state): State<AppState>,
    Path(provider): Path<String>,
    Json(body): Json<ProviderCliActionRequest>,
) -> AppResult<Json<ProviderCliActionResponse>> {
    let action = match body.action.as_str() {
        "confirm_promote" => ProviderCliApiAction::ConfirmPromote,
        "rollback" => ProviderCliApiAction::Rollback,
        "rollback_to_previous" => ProviderCliApiAction::RollbackToPrevious,
        action => return Err(AppError::bad_request(format!("unknown action: {action}"))),
    };

    if !is_supported_provider(&provider) {
        return Err(AppError::bad_request(format!(
            "unsupported provider: {provider}"
        )));
    }

    let root = runtime_root()?;

    let mut migration = load_migration_state(&root, &provider)
        .map_err(|e| AppError::internal(format!("load migration state: {e}")))?
        .ok_or_else(|| {
            AppError::not_found(format!("no migration state for provider: {provider}"))
        })?;

    if matches!(action, ProviderCliApiAction::ConfirmPromote) {
        promote_provider_migration(
            &root,
            &provider,
            &mut migration,
            body.evidence.as_deref(),
            PromotePolicy {
                clear_all_overrides: true,
                propagate_guard_errors: false,
            },
        )
        .map_err(map_promote_error)?;
    } else {
        transition(
            &mut migration,
            MigrationState::RolledBack,
            body.evidence.clone(),
        )
        .map_err(|e| {
            AppError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::Validation,
                format!("invalid transition: {e}"),
            )
        })?;
        if matches!(action, ProviderCliApiAction::RollbackToPrevious) {
            rollback_registry_previous(&root, &provider)
        } else {
            clear_provider_channel_overrides(&root, &provider)
        }
        .map_err(|e| AppError::internal(format!("update provider registry: {e}")))?;
        save_migration_state(&root, &migration)
            .map_err(|e| AppError::internal(format!("save migration state: {e}")))?;
    }

    Ok(Json(ProviderCliActionResponse {
        action: body.action,
        provider,
        state: migration_state_wire_value(&migration.state),
        updated_at: migration.updated_at,
    }))
}

#[derive(Serialize)]
pub struct ProviderCliActionResponse {
    action: String,
    provider: String,
    state: String,
    updated_at: DateTime<Utc>,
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

fn map_promote_error(error: PromoteMigrationError) -> AppError {
    use PromoteMigrationError as E;
    let validation =
        |msg| AppError::new(StatusCode::UNPROCESSABLE_ENTITY, ErrorCode::Validation, msg);
    match error {
        E::Validation(msg) => validation(msg),
        E::AdvanceTransition(e) | E::Transition(e) => {
            validation(format!("invalid transition: {e}"))
        }
        E::SaveState(e) => AppError::internal(format!("save migration state: {e}")),
        E::UpdateRegistry(e)
        | E::GuardBlocked {
            override_clear_error: Some(e),
            ..
        } => AppError::internal(format!("update provider registry: {e}")),
        E::GuardBlocked {
            blockers,
            override_clear_error: None,
        } => validation(format!("safe session guard blocked promotion: {blockers}")),
    }
}

fn is_supported_provider(provider: &str) -> bool {
    // Migration support is intentionally narrower than the public catalog.
    // A selectable provider may not yet support managed channel upgrades.
    ALL_PROVIDERS.contains(&provider)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProviderCliApiAction {
    ConfirmPromote,
    Rollback,
    RollbackToPrevious,
}
