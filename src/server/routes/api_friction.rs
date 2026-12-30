use super::respond;
use crate::app_state::AppState;
use crate::db::session_agent_resolution::{SessionAgentEvidence, resolve_session_agent_pg};
use crate::domain::ids::ChannelId;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::api_friction::{
    ApiFrictionRecordContext, ApiFrictionReport, EXECUTION_HEADER, store_api_friction_report,
};
use crate::services::chat::session_runtime::known_thread_parent;
use crate::services::chat::status::HealthRegistry;
use axum::Json;
use axum::extract::{State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode};
use serde_json::json;

#[derive(sqlx::FromRow)]
struct ActiveSession {
    session_key: String,
    channel_id: String,
    provider: String,
    discord_token_hash: String,
    active_turn_nonce: String,
}

fn inactive() -> AppError {
    AppError::new(
        StatusCode::FORBIDDEN,
        ErrorCode::Policy,
        "Run agentdesk api from an active Discord conversation turn",
    )
}

pub(super) async fn report(
    State(state): State<AppState<HealthRegistry>>,
    headers: HeaderMap,
    body: Result<Json<ApiFrictionReport>, JsonRejection>,
) -> AppResult<respond::Reply> {
    let report = respond::strict_body(body)?
        .validate()
        .map_err(AppError::bad_request)?;
    let nonce = headers
        .get(EXECUTION_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|value| !value.is_empty())
        .ok_or_else(inactive)?;
    let pool = state.require_pg_pool()?;
    let session = sqlx::query_as::<_, ActiveSession>(
        "SELECT session_key, channel_id, provider, discord_token_hash, active_turn_nonce
         FROM sessions WHERE identity_kind='discord_channel' AND closed_at IS NULL
           AND hosted_execution->>'execution_nonce'=$1 AND hosted_execution->>'state'='bound'
           AND active_turn_nonce IS NOT NULL",
    )
    .bind(nonce)
    .fetch_optional(pool)
    .await
    .map_err(respond::database_unavailable)?
    .ok_or_else(inactive)?;
    let registry = state.health_registry.as_deref().ok_or_else(inactive)?;
    let (channel_id, turn_id) = active_turn(registry, &session).await?;
    let parent = known_thread_parent(channel_id).map(|id| id.to_string());
    let agent = resolve_session_agent_pg(
        pool,
        SessionAgentEvidence {
            session_key: Some(&session.session_key),
            channel_id: Some(&session.channel_id),
            parent_channel_id: parent.as_deref(),
            ..Default::default()
        },
    )
    .await
    .ok_or_else(|| AppError::bad_request("No agent is bound to the current session"))?;
    let context = ApiFrictionRecordContext {
        agent_id: &agent,
        session_key: Some(&session.session_key),
        channel_id: channel_id.get(),
        turn_id: &turn_id,
        provider: &session.provider,
    };
    let stored = store_api_friction_report(pool, &context, &report)
        .await
        .map_err(respond::database_unavailable)?;
    Ok(respond::ok(json!({"stored": stored})))
}

async fn active_turn(
    registry: &HealthRegistry,
    session: &ActiveSession,
) -> AppResult<(ChannelId, String)> {
    let channel = session
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or_else(inactive)?;
    let runtime = registry
        .provider_runtimes()
        .await
        .into_iter()
        .find(|runtime| {
            runtime.provider.as_str() == session.provider
                && runtime.token_hash == session.discord_token_hash
        })
        .ok_or_else(inactive)?;
    let channel_id = ChannelId::new(channel);
    let snapshot = runtime
        .observed_mailbox(channel_id)
        .await
        .map_err(|_| {
            AppError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::Discord,
                "Current turn unavailable",
            )
        })?
        .ok_or_else(inactive)?;
    let message = snapshot
        .active_user_message_id
        .filter(|id| {
            crate::domain::human_input::is_discord_key(id.get())
                && !snapshot.active_turn_kind.is_background()
                && snapshot.active_turn_nonce.as_deref() == Some(session.active_turn_nonce.as_str())
                && snapshot
                    .cancel_token
                    .as_ref()
                    .is_some_and(|token| !crate::services::provider::cancel_requested(Some(token)))
        })
        .ok_or_else(inactive)?;
    Ok((
        channel_id,
        crate::db::turns::discord_turn_id(channel, message.get()),
    ))
}

#[cfg(all(test, unix))]
#[path = "api_friction_tests.rs"]
mod tests;
