use axum::{
    Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use super::agents_remote_requests::{RemoteRequest, exchange};
use super::agents_turn_deliver::card::handoff_owner;
use super::auth::{HumanInputCaller, InputResultCaller};
use super::respond::{Reply, fail, turn_pool};
use crate::config::session_hosts::local_node;
use crate::domain::provider::ProviderKind;
use crate::services::agents::delegation::{delegated_channel, request_progress};
use crate::services::agents::input_result::{
    InputResult, MAX_ORIGIN_ID_LEN, lookup, origin_channels, terminal_details,
};
use crate::services::session_forwarding as forward;
use crate::services::session_host::thread_host::execution_for;

const CONTRACT: &str = "input-result-v1";

#[derive(Debug, Deserialize)]
pub struct InputResultQuery {
    #[serde(default)]
    origin_id: Option<String>,
}

pub async fn input_result(
    _caller: InputResultCaller,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<InputResultQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, Reply> {
    let origin = query.origin_id.as_deref().map(str::trim).unwrap_or("");
    if origin.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "origin_id_required"));
    }
    if origin.len() > MAX_ORIGIN_ID_LEN {
        return Err(fail(StatusCode::BAD_REQUEST, "origin_id_too_long"));
    }
    let pool = turn_pool(state.pg_pool_ref())?;
    let mut ctx = forward::ForwardCallerContext::from(&state);
    ctx.cluster_instance_id = ctx.cluster_instance_id.or_else(local_node);
    let local = ctx.cluster_instance_id.as_deref();
    forward::enforce_receiver_fence(&headers, local, local)?;
    let unavailable = || fail(StatusCode::SERVICE_UNAVAILABLE, "input_result_unavailable");
    let id = if id == "auto" {
        crate::services::agents::delegation::bound_worker(pool, origin)
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, "origin_not_found"))?
    } else {
        id
    };
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, &id)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "agent_not_found"))?;
    let failed = |error: String| {
        tracing::warn!(agent_id = %id, %error, "input result lookup failed");
        unavailable()
    };
    let delegated = delegated_channel(pool, &id, origin).await.map_err(failed)?;
    let channels = origin_channels(&bindings, delegated);
    if !channels.is_empty()
        && let Some(result) = lookup(pool, &id, origin, &channels).await.map_err(failed)?
    {
        let body = result_body(pool, &id, origin, result).await;
        return body.map(Json).map_err(failed);
    }
    let progress = request_progress(pool, &id, origin).await.ok().flatten();
    let mut missing = (
        StatusCode::NOT_FOUND,
        Json(json!({"ok": false, "contract": CONTRACT, "error": "origin_not_found"})),
    );
    if let Some(progress) = &progress {
        missing.1.0["progress"] = progress.clone();
    }
    if forward::is_forwarded_request(&headers) {
        return Err(missing);
    }
    let unknown = |reason: &str| {
        let (status, Json(mut body)) = unavailable();
        body["reason"] = json!(reason);
        if let Some(progress) = &progress {
            body["progress"] = progress.clone();
        }
        (status, Json(body))
    };
    let mut owners = std::collections::BTreeSet::new();
    let channel_ids: Vec<_> = channels.iter().map(|c| c.channel_id.to_string()).collect();
    for (c, raw) in channels.iter().zip(&channel_ids) {
        if delegated.is_some_and(|target| target.id != c.channel_id) {
            continue;
        }
        let owner = handoff_owner(&ctx, pool, &id, &c.provider, raw)
            .await
            .map_err(|_| unknown("owner_unavailable"))?
            .or_else(|| {
                let provider = ProviderKind::from_str_or_unsupported(&c.provider);
                execution_for(c.channel_id, &provider)
                    .endpoint()
                    .map(|e| e.execution_node)
            });
        owners.extend(owner.filter(|node| Some(node.as_str()) != local));
    }
    let Some(owner) = owners.first() else {
        return Err(missing);
    };
    if owners.len() > 1 {
        return Err(unknown("owner_ambiguous"));
    }
    let resolution = forward::resolve_forward_target(&ctx, Some(owner), pool).await;
    let forward::ForwardResolution::Forward(peer) = resolution else {
        return Err(unknown("owner_unavailable"));
    };
    let agent = forward::encode_path_segment(&id);
    let path = format!("/api/agents/{agent}/input-result");
    let request = forward::trusted_request(&ctx, &peer, reqwest::Method::GET, &path)
        .map_err(|_| unknown("owner_unavailable"))?
        .query(&[("origin_id", origin)]);
    let (status, Json(body)) = forward::forward_json_response(request, "input-result", &peer).await;
    if status == StatusCode::OK
        && body["ok"] == true
        && body["contract"] == CONTRACT
        && body["agent_id"] == id
        && body["origin_id"] == origin
        && channel_ids
            .iter()
            .any(|raw| body["channel_id"] == raw.as_str())
    {
        Ok(Json(body))
    } else if status == StatusCode::NOT_FOUND && body["error"] == "origin_not_found" {
        Err(missing)
    } else {
        let reason = match body["code"].as_str().or_else(|| body["error"].as_str()) {
            Some("session_forward_failed" | "session_forward_invalid_response") => {
                return Err(unknown("owner_unavailable"));
            }
            Some(
                code @ ("caller_not_allowed"
                | "unauthorized"
                | "session_forward_owner_conflict"
                | "agent_not_found"
                | "input_result_unavailable"
                | "peer_not_allowed"
                | "host_not_allowed"),
            ) => code,
            _ => "invalid_response",
        };
        tracing::warn!(
            status = status.as_u16(),
            reason,
            "input result forwarding failed"
        );
        Err(unknown("owner_unavailable"))
    }
}

pub async fn remote_request(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<RemoteRequest>, JsonRejection>,
) -> Reply {
    let Ok(Json(body)) = body else {
        return fail(StatusCode::BAD_REQUEST, "invalid_body");
    };
    exchange(state.pg_pool_ref(), &state.config.remote_agents, &id, body).await
}

fn message_turn_id(execution_id: &str) -> Option<&str> {
    let (channel, message) = execution_id.strip_prefix("discord:")?.split_once(':')?;
    let numeric = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    (numeric(channel) && numeric(message)).then_some(execution_id)
}

async fn result_body(
    pool: &sqlx::PgPool,
    agent_id: &str,
    origin_id: &str,
    result: InputResult,
) -> Result<Value, String> {
    let reply = |channel: String, state: &str, id: Option<&str>| {
        json!({
            "ok": true, "contract": CONTRACT, "origin_id": origin_id, "agent_id": agent_id,
            "channel_id": channel, "consumption": state, "execution_id": id,
            "turn_id": id.and_then(message_turn_id), "terminal": null,
        })
    };
    let mut body = match result {
        InputResult::Accepted { channel_id } => reply(channel_id.to_string(), "accepted", None),
        InputResult::Running {
            channel_id,
            execution_id,
        } => reply(channel_id.to_string(), "consumed", Some(&execution_id)),
        InputResult::Retained(receipt) => {
            let mut body = reply(receipt.channel_id, "retained", None);
            body["retained_reason"] = json!(receipt.retained_reason);
            body
        }
        InputResult::Terminal(receipt) => {
            let details = terminal_details(pool, &receipt, agent_id).await?;
            let answer = details.answer.as_ref();
            let mut body = reply(receipt.channel_id, "consumed", Some(&receipt.turn_id));
            body["terminal"] = json!({
                "outcome": receipt.terminal_outcome,
                "confirmed_at": receipt.terminal_confirmed_at.to_rfc3339(),
                "final_answer_text": answer.map(|a| a.text.as_str()),
                "final_answer_boundary": answer.map(|a| &a.boundary),
                "final_answer_source": answer.map(|a| a.source),
                "answer_absence_reason": details.answer_absence,
                "status": details.status,
                "summary": details.summary,
                "artifacts": details.artifacts,
                "unresolved_items": details.unresolved_items,
                "blocked": details.blocked,
                "next_human_action": details.next_human_action,
                "attempted_methods": details.attempted_methods,
            });
            body
        }
    };
    if let Ok(Some(progress)) = request_progress(pool, agent_id, origin_id).await {
        body["progress"] = progress;
    }
    Ok(body)
}

#[cfg(test)]
#[path = "agents_input_result_tests.rs"]
pub(super) mod tests;
