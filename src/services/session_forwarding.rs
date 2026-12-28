use axum::http::HeaderMap;
use axum::{Json, http::StatusCode};
use reqwest::RequestBuilder;
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::error::{AppError as ServiceError, AppResult as ServiceResult, ErrorCode};

pub mod acp_cancel;
mod cancel_lookup;
pub mod probe;
pub(crate) mod trusted_target;
#[cfg(test)]
use cancel_lookup::legacy_session_key_matches_channel;
#[cfg(unix)]
pub use cancel_lookup::load_cancel_turn_hosted;
pub use cancel_lookup::load_cancel_turn_session;
pub use trusted_target::build_trusted_target;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use trusted_target::loopback_seam;
use trusted_target::{TrustedForwardTarget, TrustedTargetError};

const FORWARDED_BY_HEADER: &str = "x-agentdesk-forwarded-by";
const SESSION_OWNER_HEADER: &str = "x-agentdesk-session-owner";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditCaller {
    verified: bool,
    claimed: Option<String>,
}

impl AuditCaller {
    const HEADER: &'static str = "x-agentdesk-origin-server-admin";

    pub fn from_request(verified: bool, headers: &HeaderMap) -> Self {
        Self::direct(
            verified
                && (!is_forwarded_request(headers)
                    || headers.get(Self::HEADER).is_some_and(|v| v == "1")),
            headers,
        )
    }

    pub fn direct(verified: bool, headers: &HeaderMap) -> Self {
        let claimed = trimmed_header_value(headers, "x-agent-id")
            .or_else(|| trimmed_header_value(headers, "x-channel-id"));
        Self { verified, claimed }
    }

    pub fn forward(&self, request: RequestBuilder) -> RequestBuilder {
        let request = request.header(Self::HEADER, if self.verified { "1" } else { "0" });
        match &self.claimed {
            Some(claimed) => request.header("x-agent-id", claimed),
            None => request,
        }
    }

    pub fn actor(&self, detail: &mut Value) -> String {
        if self.verified {
            "api:server-admin".into()
        } else {
            detail["auth_strength"] = json!("none");
            unverified_actor(self.claimed.as_deref())
        }
    }
}

pub fn unverified_actor(claimed: Option<&str>) -> String {
    claimed.map_or_else(
        || "api:unauthenticated".into(),
        |name| format!("api:unverified:{}", name.escape_debug()),
    )
}

pub fn trimmed_header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[derive(Clone, Debug, PartialEq)]
pub enum ForwardResolution {
    Local,
    Forward(TrustedForwardTarget),
    Unavailable { status: StatusCode, body: Value },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelTurnSessionInfo {
    pub session_key: String,
    pub dispatch_id: Option<String>,
    pub provider_name: Option<String>,
    pub agent_id: Option<String>,
    pub requested_provider: Option<String>,
    pub owner_instance_id: Option<String>,
    pub match_rank: i64,
}

#[derive(Clone)]
pub struct ForwardCallerContext {
    pub pg_pool: Option<PgPool>,
    pub config: std::sync::Arc<crate::config::Config>,
    pub cluster_instance_id: Option<String>,
}

impl ForwardCallerContext {
    pub fn from_live_globals(pg_pool: Option<PgPool>) -> Self {
        Self {
            pg_pool,
            config: crate::config_live_reload::current()
                .unwrap_or_else(|| std::sync::Arc::new(crate::config::Config::default())),
            cluster_instance_id: Some(
                crate::services::cluster::node_registry::resolve_self_instance_id_without_config(),
            ),
        }
    }

    pub(crate) fn pg_pool_ref(&self) -> Option<&PgPool> {
        self.pg_pool.as_ref()
    }
}

pub fn is_forwarded_request(headers: &HeaderMap) -> bool {
    headers.contains_key(FORWARDED_BY_HEADER)
}

pub fn forwarded_session_owner(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(SESSION_OWNER_HEADER)
        .and_then(|value| value.to_str().ok())
}

pub(crate) fn forwarded_by(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(FORWARDED_BY_HEADER)
        .and_then(|value| value.to_str().ok())
}

pub async fn forwarder_is_at(
    state: &ForwardCallerContext,
    headers: &HeaderMap,
    peer: std::net::IpAddr,
    pool: &PgPool,
) -> bool {
    match resolve_forward_target(state, forwarded_by(headers), pool).await {
        ForwardResolution::Forward(node) => node.is_pinned_to(peer),
        ForwardResolution::Local | ForwardResolution::Unavailable { .. } => false,
    }
}

pub fn enforce_receiver_fence(
    headers: &HeaderMap,
    expected_db_owner: Option<&str>,
    local_instance_id: Option<&str>,
) -> Result<(), (StatusCode, Json<Value>)> {
    if !headers.contains_key(FORWARDED_BY_HEADER) {
        return Ok(());
    }
    let forwarded_by = forwarded_by(headers);
    let expected_header_owner = forwarded_session_owner(headers);
    let valid = forwarded_by.is_some_and(valid_instance_id)
        && expected_header_owner.is_some_and(valid_instance_id)
        && expected_db_owner.is_some_and(valid_instance_id)
        && local_instance_id.is_some_and(valid_instance_id)
        && expected_header_owner == expected_db_owner
        && expected_db_owner == local_instance_id;
    if valid {
        return Ok(());
    }
    Err((
        StatusCode::CONFLICT,
        Json(json!({
            "error": "forwarded session request reached a non-owner instance",
            "code": "session_forward_owner_conflict",
            "context": {
                "expected_owner_instance_id": expected_header_owner,
                "database_owner_instance_id": expected_db_owner,
                "receiver_instance_id": local_instance_id,
            }
        })),
    ))
}

async fn resolve_forward_target_from_nodes(
    state: &ForwardCallerContext,
    owner_instance_id: Option<&str>,
    local_instance_id: Option<&str>,
    worker_nodes: &[Value],
    required_capability: &str,
) -> ForwardResolution {
    let owner_instance_id = owner_instance_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let local_instance_id = local_instance_id
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let Some(owner) = owner_instance_id else {
        return ForwardResolution::Local;
    };
    let Some(local) = local_instance_id else {
        return ForwardResolution::Local;
    };
    if !valid_instance_id(owner) {
        return unavailable(
            "session_owner_instance_id_invalid",
            "session owner instance id is invalid",
            Some(owner),
        );
    }
    if !valid_instance_id(local) {
        return unavailable(
            "session_local_instance_id_invalid",
            "local cluster instance id is invalid",
            None,
        );
    }
    if owner == local {
        return ForwardResolution::Local;
    }

    let Some(node) = worker_nodes
        .iter()
        .find(|node| node.get("instance_id").and_then(Value::as_str) == Some(owner))
    else {
        return unavailable(
            "worker_node_missing",
            "session owner worker node is missing",
            Some(owner),
        );
    };
    if node.get("status").and_then(Value::as_str) != Some("online") {
        return unavailable(
            "worker_node_stale",
            "session owner worker node is stale",
            Some(owner),
        );
    }
    let Some(advertised_origin) = node.get("api_base_url").and_then(Value::as_str) else {
        return unavailable(
            "worker_api_base_url_missing",
            "session owner API origin advertisement is missing",
            Some(owner),
        );
    };
    let capabilities = node.get("capabilities").unwrap_or(&Value::Null);
    match build_trusted_target(
        &state.config.cluster,
        owner,
        advertised_origin,
        required_capability,
        capabilities,
    )
    .await
    {
        Ok(target) => ForwardResolution::Forward(target),
        Err(error) => unavailable_target_error(error, owner),
    }
}

fn unavailable_target_error(error: TrustedTargetError, owner: &str) -> ForwardResolution {
    tracing::warn!(
        owner_instance_id = owner,
        category = error.code(),
        "[session-forwarding] trusted target validation failed"
    );
    unavailable(error.code(), error.message(), Some(owner))
}

fn unavailable(code: &str, message: &str, owner: Option<&str>) -> ForwardResolution {
    ForwardResolution::Unavailable {
        status: StatusCode::SERVICE_UNAVAILABLE,
        body: json!({
            "error": message,
            "code": code,
            "owner_instance_id": owner,
        }),
    }
}

fn valid_instance_id(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(
            |byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.'),
        )
}

pub(crate) async fn resolve_cancel_forward_target(
    state: &ForwardCallerContext,
    owner_instance_id: Option<&str>,
    pool: &PgPool,
) -> ForwardResolution {
    resolve_forward_target_with_capability(state, owner_instance_id, pool, "cancel_forwarding_v1")
        .await
}

pub async fn resolve_forward_target(
    state: &ForwardCallerContext,
    owner_instance_id: Option<&str>,
    pool: &PgPool,
) -> ForwardResolution {
    resolve_forward_target_with_capability(state, owner_instance_id, pool, "session_forwarding")
        .await
}

async fn resolve_forward_target_with_capability(
    state: &ForwardCallerContext,
    owner_instance_id: Option<&str>,
    pool: &PgPool,
    required_capability: &str,
) -> ForwardResolution {
    let owner_instance_id = owner_instance_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let local_instance_id = state
        .cluster_instance_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if owner_instance_id.is_none()
        || local_instance_id.is_none()
        || owner_instance_id == local_instance_id
    {
        return ForwardResolution::Local;
    }

    let worker_nodes = match crate::services::cluster::node_registry::list_worker_nodes(
        pool,
        state.config.cluster.lease_ttl_secs,
    )
    .await
    {
        Ok(nodes) => nodes,
        Err(error) => {
            tracing::warn!(
                owner_instance_id,
                category = "worker_nodes_unavailable",
                error = %error,
                "[session-forwarding] target registry lookup failed"
            );
            return unavailable(
                "worker_nodes_unavailable",
                "worker node registry is unavailable for session forwarding",
                owner_instance_id,
            );
        }
    };

    resolve_forward_target_from_nodes(
        state,
        owner_instance_id,
        local_instance_id,
        &worker_nodes,
        required_capability,
    )
    .await
}

pub async fn forward_force_kill(
    state: &ForwardCallerContext,
    target: &TrustedForwardTarget,
    session_key: &str,
    reason: &str,
    caller: &AuditCaller,
) -> (StatusCode, Json<Value>) {
    let endpoint = format!(
        "/api/sessions/{}/force-kill",
        encode_path_segment(session_key)
    );
    let body = json!({ "reason": reason });
    let request = match trusted_request(state, target, reqwest::Method::POST, &endpoint) {
        Ok(request) => caller.forward(request).json(&body),
        Err(response) => return response,
    };
    forward_json_response(request, "force-kill", target).await
}

pub async fn forward_idle_cleanup(
    state: &ForwardCallerContext,
    target: &TrustedForwardTarget,
    session_key: &str,
    reason: &str,
    minimum_idle_minutes: Option<u64>,
) -> (StatusCode, Json<Value>) {
    let endpoint = format!(
        "/api/sessions/{}/idle-cleanup",
        encode_path_segment(session_key)
    );
    let request = match trusted_request(state, target, reqwest::Method::POST, &endpoint) {
        Ok(request) => {
            request.json(&json!({ "reason": reason, "minimum_idle_minutes": minimum_idle_minutes }))
        }
        Err(response) => return response,
    };
    forward_json_response(request, "idle-cleanup", target).await
}

pub async fn forward_resume_previous(
    state: &ForwardCallerContext,
    target: &TrustedForwardTarget,
    session_key: &str,
    session_id: Option<&str>,
    cwd: Option<&str>,
) -> (StatusCode, Json<Value>) {
    let endpoint = format!(
        "/api/sessions/{}/resume-previous",
        encode_path_segment(session_key)
    );
    let request = match trusted_request(state, target, reqwest::Method::POST, &endpoint) {
        Ok(request) => request.json(&json!({ "session_id": session_id, "cwd": cwd })),
        Err(response) => return response,
    };
    forward_json_response(request, "resume-previous", target).await
}

pub(crate) async fn forward_cancel_turn(
    state: &ForwardCallerContext,
    target: &TrustedForwardTarget,
    channel_id: &str,
    command: &Value,
) -> (StatusCode, Json<Value>) {
    let endpoint = format!("/api/turns/{}/cancel", encode_path_segment(channel_id));
    let request = match trusted_request(state, target, reqwest::Method::POST, &endpoint) {
        Ok(request) => request.json(command),
        Err(response) => return response,
    };
    forward_json_response(request, "cancel-turn", target).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CancelRetryDecision {
    Success,
    RetryOwner,
    Fail,
}

pub(crate) fn classify_cancel_forward_response(
    status: StatusCode,
    body: &Value,
    target: &TrustedForwardTarget,
    channel_id: &str,
) -> CancelRetryDecision {
    match status {
        StatusCode::OK => CancelRetryDecision::Success,
        StatusCode::NOT_FOUND
            if body.get("error").and_then(Value::as_str)
                == Some("no active turn found for this channel")
                && body.get("code").and_then(Value::as_str) == Some("not_found")
                && body.pointer("/context/channel_id").and_then(Value::as_str)
                    == Some(channel_id)
                && body
                    .pointer("/context/expected_owner_instance_id")
                    .and_then(Value::as_str)
                    == Some(target.owner_instance_id())
                && body
                    .pointer("/context/receiver_instance_id")
                    .and_then(Value::as_str)
                    == Some(target.owner_instance_id()) =>
        {
            CancelRetryDecision::Success
        }
        StatusCode::CONFLICT => CancelRetryDecision::RetryOwner,
        _ => CancelRetryDecision::Fail,
    }
}

pub(crate) async fn forward_cancel_with_owner_retry(
    state: &ForwardCallerContext,
    channel_id: &str,
    command: &Value,
    first_target: TrustedForwardTarget,
) -> ServiceResult<Option<Value>> {
    let (status, Json(body)) = forward_cancel_turn(state, &first_target, channel_id, command).await;
    match classify_cancel_forward_response(status, &body, &first_target, channel_id) {
        CancelRetryDecision::Success => {
            return Ok(Some(cancel_success_body(status, body, channel_id)));
        }
        CancelRetryDecision::Fail => return Err(cancel_forward_error(status, body, channel_id)),
        CancelRetryDecision::RetryOwner => {}
    }

    let pool = state.pg_pool_ref().ok_or_else(|| {
        ServiceError::internal("postgres pool unavailable for cancel owner retry")
            .with_code(ErrorCode::Database)
    })?;
    let owner = load_cancel_owner(pool, channel_id).await?;
    let resolution = resolve_cancel_forward_target(state, owner.as_deref(), pool).await;
    let retry_target = match resolution {
        ForwardResolution::Forward(target) if target != first_target => target,
        ForwardResolution::Local => return Ok(None),
        ForwardResolution::Forward(_) => {
            return Err(ServiceError::conflict(
                "cancel owner rejected the request without changing",
            )
            .with_context("channel_id", channel_id));
        }
        ForwardResolution::Unavailable { status, body } => {
            return Err(cancel_forward_error(status, body, channel_id));
        }
    };

    let (status, Json(body)) = forward_cancel_turn(state, &retry_target, channel_id, command).await;
    match classify_cancel_forward_response(status, &body, &retry_target, channel_id) {
        CancelRetryDecision::Success => Ok(Some(cancel_success_body(status, body, channel_id))),
        CancelRetryDecision::RetryOwner | CancelRetryDecision::Fail => {
            Err(cancel_forward_error(status, body, channel_id))
        }
    }
}

pub async fn forward_remote_cancel_if_needed(
    state: &ForwardCallerContext,
    headers: &HeaderMap,
    channel_id: &str,
    command: &Value,
) -> ServiceResult<Option<Value>> {
    let pool = state.pg_pool_ref().ok_or_else(|| {
        ServiceError::internal("postgres pool unavailable for cancel owner lookup")
            .with_code(ErrorCode::Database)
    })?;
    let owner = load_cancel_owner(pool, channel_id).await?;
    let resolution = resolve_cancel_forward_target(state, owner.as_deref(), pool).await;

    if let Err((_, Json(body))) = enforce_receiver_fence(
        headers,
        owner.as_deref(),
        state.cluster_instance_id.as_deref(),
    ) {
        return Err(
            ServiceError::conflict("forwarded cancel reached a non-owner instance")
                .with_context("channel_id", channel_id)
                .with_context("forward_fence", body),
        );
    }
    if is_forwarded_request(headers) {
        return Ok(None);
    }

    match resolution {
        ForwardResolution::Local => Ok(None),
        ForwardResolution::Forward(target) => {
            forward_cancel_with_owner_retry(state, channel_id, command, target).await
        }
        ForwardResolution::Unavailable { status, body } => {
            Err(cancel_forward_error(status, body, channel_id))
        }
    }
}

pub(crate) async fn load_cancel_owner(
    pool: &PgPool,
    channel_id: &str,
) -> ServiceResult<Option<String>> {
    Ok(load_cancel_turn_session(pool, channel_id)
        .await?
        .and_then(|session| session.owner_instance_id))
}

pub async fn revalidate_local_cancel_owner(
    state: &ForwardCallerContext,
    channel_id: &str,
    expected_session_key: Option<&str>,
) -> ServiceResult<()> {
    let pool = state.pg_pool_ref().ok_or_else(|| {
        ServiceError::internal("postgres pool unavailable for cancel owner revalidation")
            .with_code(ErrorCode::Database)
    })?;
    let selected = load_cancel_turn_session(pool, channel_id).await?;
    let owner = selected
        .as_ref()
        .and_then(|session| session.owner_instance_id.as_deref());
    let selected_key = selected
        .as_ref()
        .map(|session| session.session_key.as_str());
    if (owner.is_some() && owner != state.cluster_instance_id.as_deref())
        || expected_session_key.is_some_and(|expected| selected_key != Some(expected))
    {
        return Err(
            ServiceError::conflict("cancel owner changed before local mutation")
                .with_context("channel_id", channel_id)
                .with_context("owner_instance_id", owner)
                .with_context("selected_session_key", selected_key),
        );
    }
    Ok(())
}

fn cancel_success_body(status: StatusCode, body: Value, channel_id: &str) -> Value {
    if status == StatusCode::NOT_FOUND {
        json!({
            "ok": true,
            "channel_id": channel_id,
            "already_absent": true,
            "remote_response": body,
        })
    } else {
        body
    }
}

fn cancel_forward_error(status: StatusCode, body: Value, channel_id: &str) -> ServiceError {
    ServiceError::new(
        status,
        if status == StatusCode::CONFLICT {
            ErrorCode::Conflict
        } else {
            ErrorCode::Queue
        },
        body.get("error")
            .and_then(Value::as_str)
            .unwrap_or("remote cancel forwarding failed"),
    )
    .with_context("channel_id", channel_id)
    .with_context("remote_response", body)
}

pub fn trusted_request(
    state: &ForwardCallerContext,
    target: &TrustedForwardTarget,
    method: reqwest::Method,
    endpoint: &str,
) -> Result<RequestBuilder, (StatusCode, Json<Value>)> {
    let request = target.request(method, endpoint).map_err(|error| {
        tracing::error!(
            owner_instance_id = target.owner_instance_id(),
            category = error.code(),
            "[session-forwarding] trusted endpoint construction failed"
        );
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": error.message(),
                "code": error.code(),
                "owner_instance_id": target.owner_instance_id(),
            })),
        )
    })?;
    apply_node_headers(state, target, request).map_err(|error| {
        tracing::error!(
            owner_instance_id = target.owner_instance_id(),
            category = "session_forward_headers_invalid",
            "[session-forwarding] validated target rejected forwarding headers"
        );
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": error,
                "code": "session_forward_headers_invalid",
                "owner_instance_id": target.owner_instance_id(),
            })),
        )
    })
}

fn apply_node_headers(
    state: &ForwardCallerContext,
    target: &TrustedForwardTarget,
    mut request: RequestBuilder,
) -> Result<RequestBuilder, &'static str> {
    let local_instance_id = state
        .cluster_instance_id
        .as_deref()
        .ok_or("local cluster instance id is unavailable")?;
    let forwarded_by = HeaderValue::from_str(local_instance_id)
        .map_err(|_| "local cluster instance id is not a valid header value")?;
    let expected_owner = HeaderValue::from_str(target.owner_instance_id())
        .map_err(|_| "session owner instance id is not a valid header value")?;
    request = request
        .header(FORWARDED_BY_HEADER, forwarded_by)
        .header(SESSION_OWNER_HEADER, expected_owner);
    if let Some(token) = state
        .config
        .server
        .auth_token
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        request = request.bearer_auth(token);
    }
    Ok(request)
}

pub async fn forward_json_response(
    request: RequestBuilder,
    operation: &str,
    target: &TrustedForwardTarget,
) -> (StatusCode, Json<Value>) {
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(
                operation,
                owner_instance_id = target.owner_instance_id(),
                category = "session_forward_failed",
                error_kind = if error.is_timeout() {
                    "timeout"
                } else {
                    "transport"
                },
                "[session-forwarding] request failed"
            );
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "session forwarding request failed",
                    "code": "session_forward_failed",
                    "may_have_delivered": !error.is_connect(),
                    "owner_instance_id": target.owner_instance_id(),
                })),
            );
        }
    };

    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let body = response.json::<Value>().await.unwrap_or_else(|_| {
        tracing::warn!(
            operation,
            owner_instance_id = target.owner_instance_id(),
            category = "session_forward_invalid_response",
            "[session-forwarding] peer returned a non-JSON response"
        );
        json!({
            "error": "session forwarding returned a non-JSON response",
            "code": "session_forward_invalid_response",
            "owner_instance_id": target.owner_instance_id(),
        })
    });
    (status, Json(body))
}

pub fn encode_path_segment(raw: &str) -> String {
    let mut encoded = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::{
        CancelRetryDecision, ForwardResolution, TrustedForwardTarget,
        classify_cancel_forward_response, encode_path_segment, enforce_receiver_fence,
        forward_json_response, is_forwarded_request, legacy_session_key_matches_channel,
        load_cancel_owner, load_cancel_turn_session, resolve_forward_target_from_nodes,
    };
    use axum::Json;
    use axum::http::{HeaderMap, HeaderValue};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn test_target(owner: &str, origin: &str) -> TrustedForwardTarget {
        TrustedForwardTarget::for_test(owner, origin).expect("test target")
    }

    fn resolution_state(origin: Option<&str>) -> super::ForwardCallerContext {
        let mut config = crate::config::Config::default();
        if let Some(origin) = origin {
            config.cluster.nodes.insert(
                "worker-a".to_string(),
                crate::config::ClusterNodeConfig {
                    trusted_forward_origin: Some(origin.to_string()),
                    ..crate::config::ClusterNodeConfig::default()
                },
            );
        }
        super::ForwardCallerContext {
            pg_pool: None,
            config: std::sync::Arc::new(config),
            cluster_instance_id: Some("leader".to_string()),
        }
    }

    #[tokio::test]
    async fn resolve_forward_target_keeps_missing_and_local_sessions_local() {
        let state = resolution_state(None);
        assert_eq!(
            resolve_forward_target_from_nodes(
                &state,
                None,
                Some("leader"),
                &[],
                "session_forwarding",
            )
            .await,
            ForwardResolution::Local
        );
        assert_eq!(
            resolve_forward_target_from_nodes(
                &state,
                Some("worker-a"),
                None,
                &[],
                "session_forwarding",
            )
            .await,
            ForwardResolution::Local
        );
        assert_eq!(
            resolve_forward_target_from_nodes(
                &state,
                Some("leader"),
                Some("leader"),
                &[],
                "session_forwarding",
            )
            .await,
            ForwardResolution::Local
        );
    }

    #[tokio::test]
    async fn resolve_forward_target_rejects_invalid_owner_and_local_instance_ids() {
        let state = resolution_state(None);
        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a\r\nx-injected"),
            Some("leader"),
            &[],
            "session_forwarding",
        )
        .await;
        assert!(matches!(
            resolution,
            ForwardResolution::Unavailable { ref body, .. }
                if body["code"] == "session_owner_instance_id_invalid"
        ));

        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a"),
            Some("leader\r\nx-injected"),
            &[],
            "session_forwarding",
        )
        .await;
        assert!(matches!(
            resolution,
            ForwardResolution::Unavailable { ref body, .. }
                if body["code"] == "session_local_instance_id_invalid"
        ));
    }

    #[tokio::test]
    async fn resolve_forward_target_returns_trusted_foreign_owner() {
        let state = resolution_state(Some("https://203.0.113.10:8791"));
        let nodes = vec![json!({
            "instance_id": "worker-a",
            "status": "online",
            "api_base_url": "https://203.0.113.10:8791",
            "capabilities": {"agentdesk_api": {"session_forwarding": true}}
        })];
        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a"),
            Some("leader"),
            &nodes,
            "session_forwarding",
        )
        .await;
        let ForwardResolution::Forward(target) = resolution else {
            panic!("expected trusted foreign target");
        };
        assert_eq!(target.owner_instance_id(), "worker-a");
    }

    #[test]
    fn forwarded_header_is_detected_and_receiver_fence_is_exact() {
        let mut headers = HeaderMap::new();
        assert!(!is_forwarded_request(&headers));
        headers.insert(
            "x-agentdesk-forwarded-by",
            HeaderValue::from_static("leader"),
        );
        assert!(is_forwarded_request(&headers));
        assert!(enforce_receiver_fence(&headers, Some("worker-a"), Some("worker-a")).is_err());
        headers.insert(
            "x-agentdesk-session-owner",
            HeaderValue::from_static("worker-a"),
        );
        assert!(enforce_receiver_fence(&headers, Some("worker-a"), Some("worker-a")).is_ok());
        headers.insert(
            "x-agentdesk-forwarded-by",
            HeaderValue::from_bytes(b"leader\xff").expect("opaque forwarded-by header"),
        );
        assert!(enforce_receiver_fence(&headers, Some("worker-a"), Some("worker-a")).is_err());
        headers.insert(
            "x-agentdesk-forwarded-by",
            HeaderValue::from_static("leader"),
        );
        assert!(enforce_receiver_fence(&headers, Some("worker-a"), Some("worker-b")).is_err());
        headers.insert(
            "x-agentdesk-session-owner",
            HeaderValue::from_static("worker/a"),
        );
        assert!(enforce_receiver_fence(&headers, Some("worker/a"), Some("worker/a")).is_err());
        headers.insert(
            "x-agentdesk-session-owner",
            HeaderValue::from_static("worker-a"),
        );
        let (_, Json(body)) =
            enforce_receiver_fence(&headers, Some("worker-b"), Some("worker-a")).unwrap_err();
        assert_eq!(
            body["code"].as_str(),
            Some("session_forward_owner_conflict")
        );
    }

    #[tokio::test]
    async fn forward_json_response_preserves_worker_auth_failure_status() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("test listener addr");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept test request");
            let mut buffer = [0_u8; 512];
            let _ = socket.read(&mut buffer).await.expect("read request");
            let body = r#"{"error":"unauthorized"}"#;
            let response = format!(
                "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
        });

        let target = test_target("worker-a", &format!("http://{addr}"));
        let (status, Json(body)) = forward_json_response(
            target
                .request(reqwest::Method::GET, "/probe")
                .expect("probe request"),
            "probe",
            &target,
        )
        .await;

        server.await.expect("test server task");
        assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"].as_str(), Some("unauthorized"));
    }

    #[tokio::test]
    async fn stale_capability_and_missing_trust_config_fail_before_forwarding() {
        let mut config = crate::config::Config::default();
        config.cluster.nodes.insert(
            "worker-a".to_string(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some("https://worker.example:8791".to_string()),
                ..crate::config::ClusterNodeConfig::default()
            },
        );
        let state = super::ForwardCallerContext {
            pg_pool: None,
            config: std::sync::Arc::new(config.clone()),
            cluster_instance_id: Some("leader".to_string()),
        };
        let stale = vec![json!({
            "instance_id": "worker-a",
            "status": "offline",
            "api_base_url": "https://worker.example:8791",
            "capabilities": {"agentdesk_api": {"session_forwarding": true}}
        })];
        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a"),
            Some("leader"),
            &stale,
            "session_forwarding",
        )
        .await;
        assert!(matches!(
            resolution,
            super::ForwardResolution::Unavailable { ref body, .. }
                if body["code"] == "worker_node_stale"
        ));

        let online_without_capability = vec![json!({
            "instance_id": "worker-a",
            "status": "online",
            "api_base_url": "https://worker.example:8791",
            "capabilities": {"agentdesk_api": {"session_forwarding": false}}
        })];
        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a"),
            Some("leader"),
            &online_without_capability,
            "session_forwarding",
        )
        .await;
        assert!(matches!(
            resolution,
            super::ForwardResolution::Unavailable { ref body, .. }
                if body["code"] == "session_forwarding_capability_missing"
        ));

        config.cluster.nodes.clear();
        let state = super::ForwardCallerContext {
            pg_pool: None,
            config: std::sync::Arc::new(config),
            cluster_instance_id: Some("leader".to_string()),
        };
        let online = vec![json!({
            "instance_id": "worker-a",
            "status": "online",
            "api_base_url": "https://worker.example:8791",
            "capabilities": {"agentdesk_api": {"session_forwarding": true}}
        })];
        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a"),
            Some("leader"),
            &online,
            "session_forwarding",
        )
        .await;
        assert!(matches!(
            resolution,
            super::ForwardResolution::Unavailable { ref body, .. }
                if body["code"] == "trusted_forward_origin_missing"
        ));
    }

    #[tokio::test]
    async fn cleartext_rejection_never_yields_an_authenticated_request_target() {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("must-not-be-sent".to_string());
        config.cluster.nodes.insert(
            "worker-a".to_string(),
            crate::config::ClusterNodeConfig {
                trusted_forward_origin: Some("http://203.0.113.10:8791".to_string()),
                allow_private_forwarding: true,
                allow_insecure_http_forwarding: true,
                ..crate::config::ClusterNodeConfig::default()
            },
        );
        let state = super::ForwardCallerContext {
            pg_pool: None,
            config: std::sync::Arc::new(config),
            cluster_instance_id: Some("leader".to_string()),
        };
        let nodes = vec![json!({
            "instance_id": "worker-a",
            "status": "online",
            "api_base_url": "http://203.0.113.10:8791",
            "capabilities": {"agentdesk_api": {"session_forwarding": true}}
        })];

        let resolution = resolve_forward_target_from_nodes(
            &state,
            Some("worker-a"),
            Some("leader"),
            &nodes,
            "session_forwarding",
        )
        .await;
        assert!(matches!(
            resolution,
            ForwardResolution::Unavailable { ref body, .. }
                if body["code"] == "trusted_forward_insecure_transport"
        ));
    }

    #[tokio::test]
    async fn redirect_is_not_followed_and_bearer_never_reaches_redirect_target() {
        for operation in FORWARDERS {
            redirect_is_not_followed_by(operation).await;
        }
    }

    async fn redirect_is_not_followed_by(operation: &str) {
        let redirect_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind redirect listener");
        let redirect_addr = redirect_listener.local_addr().expect("redirect addr");
        let destination_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind destination listener");
        let destination_addr = destination_listener.local_addr().expect("destination addr");

        let destination = tokio::spawn(async move {
            tokio::time::timeout(
                std::time::Duration::from_millis(250),
                destination_listener.accept(),
            )
            .await
        });
        let redirect = tokio::spawn(async move {
            let (mut socket, _) = redirect_listener
                .accept()
                .await
                .expect("accept redirect request");
            let mut buffer = [0_u8; 2048];
            let read = socket
                .read(&mut buffer)
                .await
                .expect("read redirect request");
            let request = String::from_utf8_lossy(&buffer[..read]).to_ascii_lowercase();
            assert!(request.contains("authorization: bearer secret-token"));
            let response = format!(
                "HTTP/1.1 302 Found\r\nlocation: http://{destination_addr}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write redirect response");
        });

        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("secret-token".to_string());
        let state = super::ForwardCallerContext {
            pg_pool: None,
            config: std::sync::Arc::new(config),
            cluster_instance_id: Some("leader".to_string()),
        };
        let target = test_target("worker-a", &format!("http://{redirect_addr}"));
        let (status, _) = tokio::time::timeout(
            EXCHANGE_DEADLINE,
            call_forwarder(operation, &state, &target),
        )
        .await
        .unwrap_or_else(|_| panic!("{operation} got no response"));
        tokio::time::timeout(EXCHANGE_DEADLINE, redirect)
            .await
            .unwrap_or_else(|_| panic!("{operation} sent no request"))
            .expect("redirect server task");
        assert_eq!(status, axum::http::StatusCode::FOUND, "{operation}");
        let followed = destination.await.expect("destination task");
        assert!(followed.is_err(), "{operation} followed the redirect");
    }

    const FORWARDERS: [&str; 4] = [
        "force-kill",
        "idle-cleanup",
        "resume-previous",
        "cancel-turn",
    ];

    const EXCHANGE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

    async fn call_forwarder(
        operation: &str,
        state: &super::ForwardCallerContext,
        target: &TrustedForwardTarget,
    ) -> (axum::http::StatusCode, Json<serde_json::Value>) {
        let key = "host:AgentDesk-claude-a";
        match operation {
            "force-kill" => {
                super::forward_force_kill(state, target, key, "test", &Default::default()).await
            }
            "idle-cleanup" => super::forward_idle_cleanup(state, target, key, "test", None).await,
            "resume-previous" => {
                super::forward_resume_previous(state, target, key, None, None).await
            }
            "cancel-turn" => {
                let command = serde_json::json!({"force": false});
                super::forward_cancel_turn(state, target, "42", &command).await
            }
            other => panic!("unknown forwarder {other}"),
        }
    }

    fn forwarding_state(instance_id: &str) -> super::ForwardCallerContext {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some("secret-token".to_string());
        super::ForwardCallerContext {
            pg_pool: None,
            config: std::sync::Arc::new(config),
            cluster_instance_id: Some(instance_id.to_string()),
        }
    }

    async fn answer_one_request(listener: tokio::net::TcpListener) -> String {
        let (mut socket, _) = listener.accept().await.expect("accept forwarded request");
        let mut request = Vec::new();
        let mut buffer = [0_u8; 2048];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket
                .read(&mut buffer)
                .await
                .expect("read forwarded request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        let body = r#"{"ok":true}"#;
        let response = format!(
            concat!(
                "HTTP/1.1 200 OK\r\n",
                "content-type: application/json\r\n",
                "content-length: {}\r\n",
                "connection: close\r\n\r\n{}"
            ),
            body.len(),
            body
        );
        socket
            .write_all(response.as_bytes())
            .await
            .expect("write response");
        String::from_utf8_lossy(&request).to_ascii_lowercase()
    }

    #[tokio::test]
    async fn every_forwarder_sends_auth_and_owner_headers() {
        let state = forwarding_state("leader");
        for operation in FORWARDERS {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind test listener");
            let addr = listener.local_addr().expect("test listener addr");
            let target = test_target("worker-a", &format!("http://{addr}"));
            let (request, response) = tokio::join!(
                tokio::time::timeout(EXCHANGE_DEADLINE, answer_one_request(listener)),
                tokio::time::timeout(
                    EXCHANGE_DEADLINE,
                    call_forwarder(operation, &state, &target)
                ),
            );
            let request = request.unwrap_or_else(|_| panic!("{operation} sent no request"));
            if operation == "force-kill" {
                assert!(request.contains("x-agentdesk-origin-server-admin: 0"));
            }
            let (status, Json(body)) =
                response.unwrap_or_else(|_| panic!("{operation} got no response"));
            for header in [
                "authorization: bearer secret-token",
                "x-agentdesk-forwarded-by: leader",
                "x-agentdesk-session-owner: worker-a",
            ] {
                assert!(
                    request.contains(header),
                    "{operation} omitted `{header}`:\n{request}"
                );
            }
            assert_eq!(status, axum::http::StatusCode::OK, "{operation}");
            assert_eq!(body["ok"].as_bool(), Some(true), "{operation}");
        }
    }

    #[tokio::test]
    async fn invalid_forwarding_headers_send_no_authenticated_request() {
        let state = forwarding_state("bad\nheader");
        for operation in FORWARDERS {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind validation listener");
            let addr = listener.local_addr().expect("validation listener addr");
            let target = test_target("worker-a", &format!("http://{addr}"));
            let (status, Json(body)) = tokio::time::timeout(
                EXCHANGE_DEADLINE,
                call_forwarder(operation, &state, &target),
            )
            .await
            .unwrap_or_else(|_| panic!("{operation} did not answer"));
            assert_eq!(
                status,
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "{operation}"
            );
            assert_eq!(
                body["code"], "session_forward_headers_invalid",
                "{operation}"
            );
            let connected =
                tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept())
                    .await;
            assert!(connected.is_err(), "{operation} connected to the peer");
        }
    }

    #[test]
    fn encode_path_segment_escapes_session_key_separators() {
        assert_eq!(
            encode_path_segment("host:AgentDesk-codex/a b"),
            "host%3AAgentDesk-codex%2Fa%20b"
        );
    }

    #[test]
    fn cancel_retry_accepts_ack_and_authenticated_structured_not_found() {
        let target = test_target("worker-a", "http://worker-a.local:8791");
        assert_eq!(
            classify_cancel_forward_response(
                axum::http::StatusCode::OK,
                &json!({"ok": true}),
                &target,
                "42",
            ),
            CancelRetryDecision::Success
        );
        assert_eq!(
            classify_cancel_forward_response(
                axum::http::StatusCode::NOT_FOUND,
                &json!({
                    "error": "no active turn found for this channel",
                    "code": "not_found",
                    "context": {
                        "channel_id": "42",
                        "expected_owner_instance_id": "worker-a",
                        "receiver_instance_id": "worker-a"
                    },
                }),
                &target,
                "42",
            ),
            CancelRetryDecision::Success
        );
        assert_eq!(
            classify_cancel_forward_response(
                axum::http::StatusCode::NOT_FOUND,
                &json!({"error": "proxy route missing"}),
                &target,
                "42",
            ),
            CancelRetryDecision::Fail
        );
    }

    #[test]
    fn cancel_retry_reloads_owner_only_for_conflict() {
        let target = test_target("worker-a", "http://worker-a.local:8791");
        assert_eq!(
            classify_cancel_forward_response(
                axum::http::StatusCode::CONFLICT,
                &json!({}),
                &target,
                "42",
            ),
            CancelRetryDecision::RetryOwner
        );
        for status in [
            axum::http::StatusCode::BAD_GATEWAY,
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            axum::http::StatusCode::UNAUTHORIZED,
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert_eq!(
                classify_cancel_forward_response(status, &json!({}), &target, "42"),
                CancelRetryDecision::Fail
            );
        }
    }

    #[test]
    fn legacy_session_key_match_is_numeric_delimiter_aware() {
        assert!(legacy_session_key_matches_channel(
            "host:AgentDesk-claude-110",
            "110"
        ));
        assert!(!legacy_session_key_matches_channel(
            "host:AgentDesk-claude-1100",
            "110"
        ));
        assert!(!legacy_session_key_matches_channel("contains110", "110"));
        assert!(!legacy_session_key_matches_channel(
            "host:AgentDesk-claude-%_",
            "%_"
        ));
    }

    async fn insert_cancel_owner_fixture(
        pool: &sqlx::PgPool,
        session_key: &str,
        channel_id: Option<&str>,
        thread_channel_id: Option<&str>,
        instance_id: Option<&str>,
        status: &str,
    ) {
        sqlx::query(
            "INSERT INTO sessions
             (session_key, status, channel_id, thread_channel_id, instance_id, last_heartbeat)
             VALUES ($1, $2, $3, $4, $5, NOW())",
        )
        .bind(session_key)
        .bind(status)
        .bind(channel_id)
        .bind(thread_channel_id)
        .bind(instance_id)
        .execute(pool)
        .await
        .expect("insert cancel owner fixture");
    }

    #[tokio::test]
    async fn cancel_owner_reads_sessions_instance_id_for_thread_channel_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-thread",
            None,
            Some("101"),
            Some("worker-a"),
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "101").await.expect("load owner"),
            Some("worker-a".to_string())
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_owner_reads_sessions_instance_id_for_runtime_channel_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-runtime",
            Some("102"),
            None,
            Some("worker-b"),
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "102").await.expect("load owner"),
            Some("worker-b".to_string())
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_owner_ignores_disconnected_sessions_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-disconnected",
            Some("103"),
            None,
            Some("worker-c"),
            "disconnected",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "103").await.expect("load owner"),
            None
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_owner_preserves_null_instance_as_local_authority_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-null",
            Some("104"),
            None,
            None,
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "104").await.expect("load owner"),
            None
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_owner_prefers_latest_active_heartbeat_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-old",
            Some("105"),
            None,
            Some("worker-old"),
            "turn_active",
        )
        .await;
        sqlx::query("UPDATE sessions SET last_heartbeat = NOW() - INTERVAL '1 minute' WHERE session_key = $1")
            .bind("cancel-owner-old")
            .execute(&pool)
            .await
            .expect("age owner fixture");
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-new",
            Some("105"),
            None,
            Some("worker-new"),
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "105").await.expect("load owner"),
            Some("worker-new".to_string())
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_owner_matches_exact_channel_not_session_key_text_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "contains-106",
            Some("999"),
            None,
            Some("worker-wrong"),
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "106").await.expect("load owner"),
            None
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_owner_does_not_fall_back_to_agent_binding_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "cancel-owner-unrelated",
            Some("107"),
            None,
            Some("worker-unrelated"),
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "108").await.expect("load owner"),
            None
        );
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_selection_session_key_fallback_preserves_remote_owner_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "host:AgentDesk-claude-110",
            None,
            None,
            Some("worker-key"),
            "turn_active",
        )
        .await;

        let selected = load_cancel_turn_session(&pool, "110")
            .await
            .expect("load selected session")
            .expect("session-key fallback selection");
        assert_eq!(selected.session_key, "host:AgentDesk-claude-110");
        assert_eq!(selected.owner_instance_id.as_deref(), Some("worker-key"));
        assert_eq!(selected.match_rank, 1);
        let status: String = sqlx::query_scalar(
            "SELECT status FROM sessions WHERE session_key = 'host:AgentDesk-claude-110'",
        )
        .fetch_one(&pool)
        .await
        .expect("load unchanged status");
        assert_eq!(status, "turn_active");
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_selection_rejects_overlapping_and_pattern_channel_ids_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        insert_cancel_owner_fixture(
            &pool,
            "host:AgentDesk-claude-1100",
            None,
            None,
            Some("worker-overlap"),
            "turn_active",
        )
        .await;

        assert_eq!(
            load_cancel_owner(&pool, "110").await.expect("load owner"),
            None
        );
        for invalid in ["%", "_", "10%", "10_2"] {
            let error = load_cancel_owner(&pool, invalid)
                .await
                .expect_err("pattern-like channel id must be rejected");
            assert_eq!(error.status(), axum::http::StatusCode::BAD_REQUEST);
        }
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn cancel_selection_agent_provider_fallback_preserves_remote_owner_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc)
             VALUES ('cancel-agent-111', 'Cancel Agent', 'claude', '111')",
        )
        .execute(&pool)
        .await
        .expect("insert cancel agent fixture");
        sqlx::query(
            "INSERT INTO sessions
             (session_key, agent_id, provider, status, instance_id, last_heartbeat)
             VALUES ('owner-provider-fallback', 'cancel-agent-111', 'claude', 'turn_active', 'worker-provider', NOW())",
        )
        .execute(&pool)
        .await
        .expect("insert provider fallback session");

        let selected = load_cancel_turn_session(&pool, "111")
            .await
            .expect("load selected session")
            .expect("agent/provider fallback selection");
        assert_eq!(selected.session_key, "owner-provider-fallback");
        assert_eq!(
            selected.owner_instance_id.as_deref(),
            Some("worker-provider")
        );
        assert_eq!(selected.requested_provider.as_deref(), Some("claude"));
        assert_eq!(selected.match_rank, 2);
        let status: String = sqlx::query_scalar(
            "SELECT status FROM sessions WHERE session_key = 'owner-provider-fallback'",
        )
        .fetch_one(&pool)
        .await
        .expect("load unchanged status");
        assert_eq!(status, "turn_active");
        pg_db.drop().await;
    }

    #[tokio::test]
    async fn parent_channel_cancel_finds_the_remote_thread_turn_of_each_provider_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, provider_channels)
             VALUES ('two-ai', 'two-ai', 'claude', '9307301', $1)",
        )
        .bind(serde_json::json!({"claude": "9307301", "antigravity": "9307302"}))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id,
                                   thread_channel_id, instance_id, last_heartbeat)
             VALUES ('thread-claude', 'two-ai', 'claude', 'turn_active', '9307311', '9307311', 'worker-claude', NOW()),
                    ('thread-agy', 'two-ai', 'antigravity', 'turn_active', '9307312', '9307312', 'worker-agy', NOW())",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut owners = Vec::new();
        for parent in ["9307301", "9307302"] {
            owners.push(load_cancel_owner(&pool, parent).await.unwrap());
        }
        pg_db.drop().await;
        assert_eq!(
            owners,
            [Some("worker-claude".into()), Some("worker-agy".into())]
        );
    }

    #[tokio::test]
    async fn cancel_owner_returns_none_when_no_session_exists_pg() {
        let pg_db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;
        assert_eq!(
            load_cancel_owner(&pool, "109").await.expect("load owner"),
            None
        );
        pg_db.drop().await;
    }
}
