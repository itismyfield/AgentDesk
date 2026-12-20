use std::net::SocketAddr;

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
};
use poise::serenity_prelude::ChannelId;
use serde_json::{Value, json};

use super::{AgentHandoffBody, AppState, pg_required_response};
use crate::domain::agent_handoff::AgentHandoffChannelKind;
use crate::services::discord::agent_handoff::thread_worker::{self, Request};

type Reply = (StatusCode, Json<Value>);

fn fail(status: StatusCode, reason: &str) -> Reply {
    (status, Json(json!({"ok": false, "error": reason})))
}

pub(super) async fn run(
    state: &AppState,
    agent: &str,
    body: &AgentHandoffBody,
    parent: &str,
    (headers, peer): (&HeaderMap, Option<SocketAddr>),
) -> Reply {
    if super::super::auth::human_input_caller(&state.config, headers, peer).is_none() {
        return fail(StatusCode::FORBIDDEN, "caller_not_allowed");
    }
    let numeric = |value: &str| value.trim().parse::<u64>().ok().filter(|id| *id > 0);
    let Some(parent) = numeric(parent) else {
        return fail(StatusCode::BAD_REQUEST, "thread_worker_parent_invalid");
    };
    let context = headers
        .get("x-channel-id")
        .and_then(|value| value.to_str().ok());
    if context.and_then(numeric) != Some(parent)
        || agent.trim() != body.from_agent_id.trim()
        || body.delegation != Some(true)
    {
        return fail(StatusCode::FORBIDDEN, "thread_worker_context_mismatch");
    }
    if body.metadata.is_some()
        || body.source.is_some()
        || body.expect_reply.is_some()
        || body.prefix.is_some()
    {
        return fail(StatusCode::BAD_REQUEST, "thread_worker_options_invalid");
    }
    let Some(origin_id) = body
        .origin_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return fail(StatusCode::BAD_REQUEST, "thread_worker_origin_required");
    };
    let kind = body
        .channel_kind
        .as_deref()
        .map(|kind| AgentHandoffChannelKind::parse(Some(kind)))
        .transpose();
    let kind = match kind {
        Ok(kind) => kind,
        Err(error) => return fail(StatusCode::BAD_REQUEST, error),
    };
    let Some(pool) = state.pg_pool_ref() else {
        return pg_required_response();
    };
    let Some(registry) = state.health_registry.as_ref() else {
        return fail(
            StatusCode::SERVICE_UNAVAILABLE,
            "thread_worker_runtime_unavailable",
        );
    };
    let agent = agent.trim();
    let bindings = match crate::db::agents::load_agent_channel_bindings_pg(pool, agent).await {
        Ok(Some(bindings)) => bindings,
        Ok(None) => return fail(StatusCode::FORBIDDEN, "thread_worker_parent_forbidden"),
        Err(_) => {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "thread_worker_bindings_unavailable",
            );
        }
    };
    let parent_turn_id = super::super::agents_turn_target::handoff_parent_turn_id(
        pool,
        registry,
        Some(&bindings),
        agent,
        body.parent_turn_id.as_deref(),
    )
    .await;
    match thread_worker::run(
        registry,
        pool,
        Request {
            agent,
            bindings: &bindings,
            parent_turn_id: parent_turn_id.as_deref(),
            parent: ChannelId::new(parent),
            origin_id,
            prompt: &body.prompt,
            channel_kind: kind,
        },
    )
    .await
    {
        Ok(value) => (StatusCode::OK, Json(value)),
        Err(error) => (error.status(), Json(error.body())),
    }
}
