#![cfg(unix)]

use std::io::ErrorKind::{ConnectionRefused, NotFound};
use std::path::Path;

use axum::http::HeaderMap;
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, http_force::herdr_execution};
use crate::services::agy_acp::relay::{CancelExecution, cancel_execution};

const EXECUTION: &str = "x-agentdesk-acp-execution";
const CAPABILITY: &str = "recorded_acp_cancel_v1";

pub async fn cancel(
    state: &ForwardCallerContext,
    headers: &HeaderMap,
    channel: &str,
    force: bool,
) -> ServiceResult<Option<Value>> {
    let pinned = headers.get(EXECUTION);
    let moved = || ServiceError::conflict("recorded ACP cancel execution changed");
    let missed = || ServiceError::not_found("no active turn found for this channel");
    if force || is_forwarded_request(headers) != pinned.is_some() {
        return pinned.map_or(Ok(None), |_| Err(moved()));
    }
    let (Some(pool), Ok(destination)) = (state.pg_pool_ref(), channel.parse::<u64>()) else {
        return Ok(None);
    };
    let db_error = |error| ServiceError::internal(format!("select recorded ACP cancel: {error}"));
    let mut tx = pool.begin().await.map_err(db_error)?;
    let rows: Vec<(String, Option<String>, String, Value)> = sqlx::query_as(
        "SELECT session_key, instance_id, discord_token_hash, hosted_execution
           FROM sessions
          WHERE status = 'disconnected' AND provider = 'antigravity' AND identity_kind = 'discord_channel'
            AND COALESCE(thread_channel_id, channel_id) = $1
            AND discord_token_hash IS NOT NULL
            AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL
          ORDER BY id LIMIT 2 FOR UPDATE",
    )
    .bind(channel)
    .fetch_all(&mut *tx)
    .await
    .map_err(db_error)?;
    if rows.is_empty()
        || cancel_lookup::select(&mut *tx, channel, |_| Ok(()))
            .await?
            .is_some()
    {
        return pinned.map_or(Ok(None), |_| Err(moved()));
    }
    let [(key, Some(owner), token, raw)] = rows.as_slice() else {
        return Err(moved());
    };
    let identity = ["antigravity", "discord_channel", token, channel].map(|s| Some(s.to_owned()));
    let record = herdr_execution(Some(raw), &identity)
        .filter(|record| record.state == HostedState::Bound && record.owner.owner_node == *owner)
        .ok_or_else(missed)?;
    let source = record
        .source_ref
        .initial_source
        .as_deref()
        .unwrap_or_default();
    let (log, dir) = source.split_once(':').ok_or_else(missed)?;
    let nonce = Uuid::parse_str(&record.execution_nonce).map_err(|_| missed())?;
    let log_id = Uuid::parse_str(log).map_err(|_| missed())?;
    let proof = format!("{nonce}:{log_id}");
    if pinned.is_some_and(|header| header.to_str().ok() != Some(&proof))
        || enforce_receiver_fence(headers, Some(owner), state.cluster_instance_id.as_deref())
            .is_err()
    {
        return Err(moved());
    }
    if state.cluster_instance_id.as_deref() != Some(owner) {
        tx.rollback().await.map_err(db_error)?;
        let resolution =
            resolve_forward_target_with_capability(state, Some(owner), pool, CAPABILITY).await;
        let target = match resolution {
            ForwardResolution::Forward(target) => target,
            ForwardResolution::Unavailable { status, body } => {
                return Err(cancel_forward_error(status, body, channel));
            }
            ForwardResolution::Local => return Err(moved()),
        };
        let endpoint = format!("/api/turns/{channel}/cancel");
        let request = trusted_request(state, &target, reqwest::Method::POST, &endpoint)
            .map_err(|(status, body)| cancel_forward_error(status, body.0, channel))?
            .header(EXECUTION, proof);
        let (status, body) = forward_json_response(request, "recorded-acp-cancel", &target).await;
        if !status.is_success() {
            return Err(cancel_forward_error(status, body.0, channel));
        }
        return Ok(Some(body.0));
    }
    // The row lock outlives the HTTP client and covers relay admission.
    let execution = CancelExecution {
        destination,
        nonce,
        log_id,
        owner_node: owner.clone(),
    };
    let dir = Path::new(dir).to_owned();
    if !dir.is_absolute() {
        return Err(missed());
    }
    let admitted = tokio::spawn(async move {
        let _authority = tx;
        cancel_execution(&dir, execution).await
    })
    .await
    .map_err(|error| ServiceError::internal(format!("recorded ACP cancel task: {error}")))?;
    match admitted {
        Ok(true) => Ok(Some(
            json!({"ok": true, "channel_id": channel, "session_key": key,
            "lifecycle_path": "recorded-acp-cancel"}),
        )),
        Err(error) if !matches!(error.kind(), NotFound | ConnectionRefused) => Err(
            ServiceError::internal(format!("recorded ACP cancel outcome unavailable: {error}")),
        ),
        _ => Err(missed()),
    }
}
