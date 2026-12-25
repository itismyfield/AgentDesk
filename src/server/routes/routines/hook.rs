use std::net::SocketAddr;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, FromRequest, Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    handlers::run_now_core,
    helpers::{ensure_routine_runtime_runnable, load_run_now_scripts, routine_store},
    responses::store_error,
};
use crate::{
    error::AppResult,
    server::routes::{AppState, auth::is_tailnet_peer},
    services::routines::HookClaim,
};

pub(super) fn issue_hook_token() -> String {
    let mut secret = [0u8; 32];
    OsRng.fill_bytes(&mut secret);
    URL_SAFE_NO_PAD.encode(secret)
}

pub(crate) async fn routine_hook(
    State(state): State<AppState>,
    Path((id, token)): Path<(String, String)>,
    request: Request,
) -> AppResult<Response> {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0);
    if !peer.is_some_and(|addr| addr.ip().to_canonical().is_loopback()) && !is_tailnet_peer(peer) {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let headers = request.headers().clone();
    let body = match Bytes::from_request(request, &state).await {
        Ok(body) => body,
        Err(rejection) => return Ok(rejection.into_response()),
    };
    ensure_routine_runtime_runnable(&state.config.routines)?;
    let store = routine_store(&state)?;
    let not_found = || (StatusCode::NOT_FOUND, Json(json!({"error":"not found"}))).into_response();
    let Some(placement) = store
        .run_placement(&id, Some(&token))
        .await
        .map_err(store_error)?
    else {
        return Ok(not_found());
    };
    if let Some(response) = super::handlers::forward_run(
        &state,
        &store,
        &id,
        &placement,
        &headers,
        super::handlers::ForwardRun::Hook(&token, body.clone()),
    )
    .await?
    {
        return Ok(response);
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map_or(&[][..], |value| value.as_bytes());
    let delivery = headers
        .get("idempotency-key")
        .or_else(|| headers.get("x-github-delivery"));
    let mut hash = Sha256::new();
    if let Some(delivery) = delivery {
        hash.update(b"id\0");
        hash.update(delivery.as_bytes());
    } else {
        hash.update(b"body\0");
        hash.update(content_type);
        hash.update(b"\0");
        hash.update(&body);
    }
    let key = hex::encode(&hash.finalize()[..16]);
    let claimed = match store
        .claim_hook_run(&id, &token, &key, &placement)
        .await
        .map_err(store_error)?
    {
        HookClaim::NotFound => {
            return Ok(not_found());
        }
        HookClaim::Duplicate => {
            return Ok(
                Json(json!({"action":"skip","reason":"duplicate_delivery","run_id":null}))
                    .into_response(),
            );
        }
        HookClaim::Busy => {
            return Ok((StatusCode::CONFLICT, [(header::RETRY_AFTER, "60")]).into_response());
        }
        HookClaim::Claimed(claimed) => *claimed,
    };
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let trigger = json!({
        "source": "hook", "deliveryKey": key,
        "deliveryId": delivery.map(|value| String::from_utf8_lossy(value.as_bytes())),
        "contentType": String::from_utf8_lossy(content_type),
        "text": parsed.is_none().then(|| String::from_utf8_lossy(&body)),
        "body": parsed, "bytes": body.len(),
    });
    let loader = load_run_now_scripts(&state.config.routines.script_dirs()).await;
    if let Err(error) = &loader {
        store
            .fail_run(&claimed.run_id, error.message(), None, None)
            .await
            .map_err(store_error)?;
    }
    let (outcome, _) = run_now_core(&state, &store, &loader?, claimed, Some(trigger)).await?;
    let mut response =
        json!({"run_id": outcome.run_id, "action": outcome.action, "status": outcome.status});
    if let Some(reason) = outcome
        .result_json
        .as_ref()
        .and_then(|result| result.get("reason"))
        .and_then(Value::as_str)
    {
        response["reason"] = json!(reason);
    }
    Ok(Json(response).into_response())
}
