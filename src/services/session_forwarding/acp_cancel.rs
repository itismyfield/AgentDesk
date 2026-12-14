#![cfg(unix)]

use std::io::ErrorKind::{ConnectionRefused, NotFound};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::http::HeaderMap;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, http_force::herdr_execution};
use crate::services::agy_acp::relay::{CancelExecution, cancel_execution};
use crate::services::turn_orchestrator::ChannelMailboxRegistry;

const EXECUTION: &str = "x-agentdesk-acp-execution";
const CAPABILITY: &str = "recorded_acp_cancel_v1";

fn moved() -> ServiceError {
    ServiceError::conflict("recorded ACP cancel execution changed")
}

fn missed() -> ServiceError {
    ServiceError::not_found("no active turn found for this channel")
}

fn db_error(error: sqlx::Error) -> ServiceError {
    ServiceError::internal(format!("select recorded ACP cancel: {error}"))
}

type CandidateRow = (String, Option<String>, String, Value, Option<String>);

struct Target {
    key: String,
    dir: PathBuf,
    runtime_root: String,
    execution: CancelExecution,
}

async fn locked_target(
    tx: &mut Transaction<'_, Postgres>,
    channel: &str,
    destination: NonZeroU64,
    token_hash: Option<&str>,
) -> ServiceResult<Option<Target>> {
    let rows: Vec<CandidateRow> = sqlx::query_as(
        "SELECT session_key, instance_id, discord_token_hash, hosted_execution, active_turn_nonce
           FROM sessions
          WHERE status IN ('disconnected', 'turn_active')
            AND provider = 'antigravity' AND identity_kind = 'discord_channel'
            AND COALESCE(thread_channel_id, channel_id) = $1 AND active_dispatch_id IS NULL
            AND discord_token_hash IS NOT NULL AND ($2::text IS NULL OR discord_token_hash = $2)
            AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL
          ORDER BY id LIMIT 2 FOR UPDATE",
    )
    .bind(channel)
    .bind(token_hash)
    .fetch_all(&mut **tx)
    .await
    .map_err(db_error)?;
    let [(key, Some(owner), token, raw, turn)] = rows.as_slice() else {
        return if rows.is_empty() {
            Ok(None)
        } else {
            Err(moved())
        };
    };
    let selected = cancel_lookup::select(&mut **tx, channel, |row| {
        let hash = row.try_get::<Option<String>, _>("discord_token_hash")?;
        let hosted = row.try_get::<Option<Value>, _>("hosted_execution")?;
        Ok(hash.as_ref() == Some(token) && hosted.as_ref() == Some(raw))
    })
    .await?;
    if selected.is_some_and(|(row, same_source)| {
        !same_source
            || row.match_rank != 0
            || row.session_key != *key
            || row.provider_name.as_deref() != Some("antigravity")
            || row.owner_instance_id.as_ref() != Some(owner)
    }) {
        return Ok(None);
    }
    let identity = ["antigravity", "discord_channel", token, channel].map(|s| Some(s.to_owned()));
    let record = herdr_execution(Some(raw), &identity)
        .filter(|record| record.state == HostedState::Bound && record.owner.owner_node == *owner)
        .ok_or_else(missed)?;
    let (log, dir) = record
        .source_ref
        .initial_source
        .as_deref()
        .and_then(|source| source.split_once(':'))
        .ok_or_else(missed)?;
    let uuid = |value: &str| {
        Uuid::parse_str(value)
            .ok()
            .filter(|id| !id.is_nil())
            .ok_or_else(missed)
    };
    let dir = PathBuf::from(dir);
    if !dir.is_absolute() {
        return Err(missed());
    }
    Ok(Some(Target {
        key: key.clone(),
        dir,
        runtime_root: record.owner.runtime_root,
        execution: CancelExecution {
            destination: destination.get(),
            nonce: uuid(&record.execution_nonce)?,
            log_id: uuid(log)?,
            owner_node: owner.clone(),
            turn_nonce: uuid(turn.as_deref().ok_or_else(missed)?)?,
        },
    }))
}

async fn admit(
    tx: Transaction<'static, Postgres>,
    dir: PathBuf,
    execution: CancelExecution,
    allow_current_token: bool,
) -> ServiceResult<bool> {
    tokio::spawn(async move {
        let operate = async {
            let channel = NonZeroU64::new(execution.destination)
                .ok_or_else(moved)?
                .into();
            if let Some(mailbox) = ChannelMailboxRegistry::global_handle(channel) {
                let snapshot = mailbox.try_snapshot().await.map_err(|_| moved())?;
                if !ChannelMailboxRegistry::global_handle(channel)
                    .is_some_and(|current| current.same_actor(&mailbox))
                {
                    return Err(moved());
                }
                if let Some(token) = snapshot.cancel_token {
                    let same_turn = |value: Option<&str>| {
                        value.and_then(|value| Uuid::parse_str(value).ok())
                            == Some(execution.turn_nonce)
                    };
                    if !allow_current_token
                        || !same_turn(token.turn_nonce())
                        || !same_turn(snapshot.active_turn_nonce.as_deref())
                        || snapshot.active_user_message_id.is_none()
                    {
                        return Err(moved());
                    }
                    let result = mailbox
                        .cancel_active_turn_if_current_with_reason(
                            token,
                            "user_cancel_recorded_acp".into(),
                        )
                        .await;
                    return result.token.map_or_else(|| Err(moved()), |_| Ok(true));
                }
                if snapshot.active_turn_nonce.is_some() || snapshot.active_user_message_id.is_some()
                {
                    return Err(moved());
                }
            }
            match cancel_execution(&dir, execution).await {
                Ok(sent) => Ok(sent),
                Err(error) if matches!(error.kind(), NotFound | ConnectionRefused) => Ok(false),
                Err(error) => Err(ServiceError::internal(format!(
                    "recorded ACP cancel outcome unavailable: {error}"
                ))),
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(2), operate).await;
        drop(tx);
        result.map_err(|_| ServiceError::internal("recorded ACP cancel outcome timed out"))?
    })
    .await
    .map_err(|error| ServiceError::internal(format!("recorded ACP cancel task: {error}")))?
}

pub async fn cancel_recovered_local(
    pool: &PgPool,
    (token_hash, node, root): (&str, &str, &Path),
    destination: NonZeroU64,
    (execution, turn): (Uuid, Uuid),
) -> ServiceResult<Option<bool>> {
    let mut tx = pool.begin().await.map_err(db_error)?;
    let Some(target) = locked_target(
        &mut tx,
        &destination.to_string(),
        destination,
        Some(token_hash),
    )
    .await?
    else {
        return Ok(None);
    };
    if target.execution.owner_node != node
        || Path::new(&target.runtime_root) != root
        || target.execution.nonce != execution
        || target.execution.turn_nonce != turn
    {
        return Err(moved());
    }
    admit(tx, target.dir, target.execution, false)
        .await
        .map(Some)
}

pub async fn cancel(
    state: &ForwardCallerContext,
    headers: &HeaderMap,
    channel: &str,
    force: bool,
) -> ServiceResult<Option<Value>> {
    let pinned = headers.get(EXECUTION);
    if force || is_forwarded_request(headers) != pinned.is_some() {
        return pinned.map_or(Ok(None), |_| Err(moved()));
    }
    let (Some(pool), Some(destination)) = (
        state.pg_pool_ref(),
        channel.parse::<u64>().ok().and_then(NonZeroU64::new),
    ) else {
        return Ok(None);
    };
    let mut tx = pool.begin().await.map_err(db_error)?;
    let Some(Target {
        key,
        dir,
        execution,
        ..
    }) = locked_target(&mut tx, channel, destination, None).await?
    else {
        return pinned.map_or(Ok(None), |_| Err(moved()));
    };
    let owner = &execution.owner_node;
    let proof = format!(
        "{}:{}:{}",
        execution.nonce, execution.log_id, execution.turn_nonce
    );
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
    if !admit(tx, dir, execution, true).await? {
        return Err(missed());
    }
    Ok(Some(
        json!({"ok": true, "channel_id": channel, "session_key": key,
        "lifecycle_path": "recorded-acp-cancel"}),
    ))
}
