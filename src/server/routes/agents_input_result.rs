use axum::{
    Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::AppState;
use super::agents_remote_requests::{RemoteRequest, exchange};
use super::auth::HumanInputCaller;
use super::respond::{Reply, fail, turn_pool};
use crate::services::agents::delegation::delegated_channel;
use crate::services::agents::input_result::{
    InputResult, MAX_ORIGIN_ID_LEN, lookup, origin_channels, terminal_details,
};

const CONTRACT: &str = "input-result-v1";

#[derive(Debug, Deserialize)]
pub struct InputResultQuery {
    #[serde(default)]
    origin_id: Option<String>,
}

pub async fn input_result(
    _caller: HumanInputCaller,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<InputResultQuery>,
) -> Result<Json<Value>, Reply> {
    let origin = query.origin_id.as_deref().map(str::trim).unwrap_or("");
    if origin.is_empty() {
        return Err(fail(StatusCode::BAD_REQUEST, "origin_id_required"));
    }
    if origin.len() > MAX_ORIGIN_ID_LEN {
        return Err(fail(StatusCode::BAD_REQUEST, "origin_id_too_long"));
    }
    let pool = turn_pool(state.pg_pool_ref())?;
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
        return result_body(pool, &id, origin, result)
            .await
            .map(Json)
            .map_err(|error| {
                tracing::warn!(agent_id = %id, %error, "input result answer read failed");
                unavailable()
            });
    }
    Err((
        StatusCode::NOT_FOUND,
        Json(json!({"ok": false, "contract": CONTRACT, "error": "origin_not_found"})),
    ))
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
    let mut parts = execution_id.split(':');
    let numeric = |part: Option<&str>| part.is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()));
    (parts.next() == Some("discord")
        && numeric(parts.next())
        && numeric(parts.next())
        && parts.next().is_none())
    .then_some(execution_id)
}

async fn result_body(
    pool: &sqlx::PgPool,
    agent_id: &str,
    origin_id: &str,
    result: InputResult,
) -> Result<Value, String> {
    let (channel_id, execution_id, terminal) = match result {
        InputResult::Accepted { channel_id } => {
            return Ok(json!({
                "ok": true, "contract": CONTRACT, "origin_id": origin_id, "agent_id": agent_id,
                "channel_id": channel_id.to_string(), "consumption": "accepted",
                "execution_id": null, "turn_id": null, "terminal": null,
            }));
        }
        InputResult::Running {
            channel_id,
            execution_id,
        } => (channel_id.to_string(), execution_id, Value::Null),
        InputResult::Retained(receipt) => {
            return Ok(json!({
                "ok": true, "contract": CONTRACT, "origin_id": origin_id, "agent_id": agent_id,
                "channel_id": receipt.channel_id, "consumption": "retained",
                "retained_reason": receipt.retained_reason,
                "execution_id": null, "turn_id": null, "terminal": null,
            }));
        }
        InputResult::Terminal(receipt) => {
            let details = terminal_details(pool, &receipt, agent_id).await?;
            let answer = details.answer.as_ref();
            (
                receipt.channel_id,
                receipt.turn_id,
                json!({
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
                }),
            )
        }
    };
    Ok(json!({
        "ok": true,
        "contract": CONTRACT,
        "origin_id": origin_id,
        "agent_id": agent_id,
        "channel_id": channel_id,
        "consumption": "consumed",
        "execution_id": execution_id,
        "turn_id": message_turn_id(&execution_id),
        "terminal": terminal,
    }))
}

#[cfg(test)]
#[path = "agents_input_result_tests.rs"]
pub(super) mod tests;
