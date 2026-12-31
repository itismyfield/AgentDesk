use crate::domain::ids::ChannelId;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::header,
    response::IntoResponse,
};
use serde::Deserialize;

use crate::db::{
    prompt_manifests, provider_session_prompts, provider_session_prompts::SessionPrompt,
};
use crate::domain::memory::AnchorRecord;
use crate::domain::provider::ProviderKind;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::{chat::prompt::audit, memory::backend_state};

use super::respond::require_config_pool;
use super::{AppState, agents_turn_target::resolve_agent_turn_target};

pub(super) mod anchors;
pub(super) mod projection;
#[cfg(test)]
mod tests;

pub(super) struct Snapshot {
    saved: SessionPrompt,
    anchors: Option<Vec<AnchorRecord>>,
}

impl Snapshot {
    fn decode(saved: SessionPrompt) -> Result<Self, serde_json::Error> {
        let anchors = saved
            .anchors
            .as_ref()
            .map(|json| Vec::<AnchorRecord>::deserialize(&json.0))
            .transpose()?;
        Ok(Self { saved, anchors })
    }
}

#[derive(Deserialize)]
pub(super) struct AuditQuery {
    provider: Option<String>,
}

fn database_error() -> AppError {
    AppError::database("prompt audit query failed")
}

async fn load_snapshot(
    pool: &sqlx::PgPool,
    state: &AppState,
    id: &str,
    params: AuditQuery,
) -> AppResult<(ProviderKind, Option<String>, Option<Snapshot>)> {
    let registry = state.health_registry.as_deref();
    let target = resolve_agent_turn_target(pool, registry, id, None, None)
        .await
        .map_err(|(status, _)| {
            AppError::new(status, ErrorCode::Config, "agent binding unavailable")
        })?;
    let provider = target.provider;
    if let Some(requested) = params.provider.as_deref()
        && ProviderKind::from_str(requested).as_ref() != Some(&provider)
    {
        return Err(AppError::new(
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            ErrorCode::Config,
            "agent binding unavailable",
        ));
    }
    let channel = target.channel_id;
    let current = if let Some(registry) = registry
        && let Some(shared) = registry
            .shared_for_provider_on_channel(&provider, ChannelId::new(channel))
            .await
    {
        audit::current_session(&shared, &provider, channel).await
    } else {
        None
    };
    let channel = channel.to_string();
    let snapshot = match current.as_deref() {
        Some(session) => {
            provider_session_prompts::fetch(pool, provider.as_str(), &channel, session).await
        }
        None => provider_session_prompts::fetch_latest(pool, provider.as_str(), &channel).await,
    }
    .map_err(|_| database_error())?
    .map(Snapshot::decode)
    .transpose()
    .map_err(|_| database_error())?;
    Ok((provider, current, snapshot))
}

pub(super) async fn prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AuditQuery>,
) -> AppResult<impl IntoResponse> {
    let pool = require_config_pool(state.pg_pool_ref())?;
    let (provider, current, snapshot) = load_snapshot(pool, &state, &id, query).await?;
    let snapshot = snapshot.map(|snapshot| snapshot.saved);
    let manifest = match &snapshot {
        Some(snapshot) => {
            prompt_manifests::fetch_prompt_manifest(Some(pool), &snapshot.source_turn_id)
                .await
                .map_err(|_| database_error())?
                .filter(|manifest| manifest.channel_id == snapshot.channel_id)
        }
        None => None,
    };
    let canon = audit::canon(&state.config, &id, &provider);
    let body = projection::prompt_response(
        &id,
        &provider,
        current,
        snapshot.as_ref(),
        manifest.as_ref(),
        &canon,
    );
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

pub(super) async fn anchors(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AuditQuery>,
) -> AppResult<impl IntoResponse> {
    let pool = require_config_pool(state.pg_pool_ref())?;
    let (provider, current, snapshot) = load_snapshot(pool, &state, &id, query).await?;
    let health = backend_state(crate::domain::memory::MemoryBackendKind::Memento);
    let canon = audit::canon(&state.config, &id, &provider);
    let body = anchors::response(&id, &provider, current, snapshot.as_ref(), health, &canon);
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}
