use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::extract::{OriginalUri, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use adk_mobile::services::mobile::device::{self, Refused, SignedRequest};

use super::request_actor::{DashboardState, OriginRule, require_owner, same_origin};
use super::respond::{database_unavailable, refusal};
use super::user_session::configured_owner;
use crate::config::MobileConfig;
use crate::db::mobile_devices::{
    self, Claim, DeviceKey, DeviceState, MobileDevice, Opened, PairingRequest,
};
use crate::db::user_sessions::{Pairing, PairingState};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::chat::status::HealthRegistry;

pub(super) mod cards;

const BODY_LIMIT: usize = 16 * 1024;
const PRESS_BODY_LIMIT: usize = 12 * crate::services::chat::a2ui::CARD_BYTES + 4096;
const FOREIGN_CREDENTIALS: [&str; 4] = ["authorization", "cookie", "x-agent-id", "x-channel-id"];

#[derive(Clone)]
pub(super) struct Mobile {
    dashboard: DashboardState,
    config: MobileConfig,
    registry: Option<Arc<HealthRegistry>>,
}

impl Mobile {
    pub fn new(
        dashboard: DashboardState,
        config: MobileConfig,
        registry: Option<Arc<HealthRegistry>>,
    ) -> Self {
        Self {
            dashboard,
            config,
            registry,
        }
    }

    fn owned(&self) -> AppResult<(PgPool, u64)> {
        let owner = configured_owner(&self.dashboard)?;
        Ok((self.dashboard.pool()?.clone(), owner))
    }
}

struct Caller {
    pool: PgPool,
    owner: u64,
    origin: String,
    key: String,
    body: Bytes,
    now: i64,
}

fn unauthorized(reason: &str, message: &str) -> AppError {
    refusal(StatusCode::UNAUTHORIZED, ErrorCode::Policy, reason, message)
}

fn invalid_request(message: &str) -> AppError {
    let status = StatusCode::BAD_REQUEST;
    refusal(status, ErrorCode::Validation, "invalid_request", message)
}

fn conflict(reason: &str, message: &str) -> AppError {
    AppError::conflict(message).with_context("reason", reason)
}

async fn caller(mobile: &Mobile, request: Request) -> AppResult<Caller> {
    caller_with_limit(mobile, request, BODY_LIMIT).await
}

async fn caller_with_limit(mobile: &Mobile, request: Request, limit: usize) -> AppResult<Caller> {
    let origin = mobile.config.public_origin.clone().ok_or_else(|| {
        refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "mobile_not_open",
            "mobile.public_origin is not configured",
        )
    })?;
    let (parts, body) = request.into_parts();
    if FOREIGN_CREDENTIALS
        .iter()
        .any(|name| parts.headers.contains_key(*name))
    {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "agent_request",
            "a device request carries only its own signature",
        ));
    }
    let body = to_bytes(body, limit).await.map_err(|_| {
        invalid_request(&format!(
            "the body is unreadable or larger than {} KB",
            limit / 1024
        ))
    })?;
    let uri = parts
        .extensions
        .get::<OriginalUri>()
        .map_or(&parts.uri, |uri| &uri.0);
    let mut proofs = parts.headers.get_all("dpop").iter();
    let proof = match (proofs.next(), proofs.next(), uri.query()) {
        (Some(proof), None, None) => proof.to_str().ok(),
        _ => None,
    };
    let now = Utc::now().timestamp();
    let request = SignedRequest {
        method: parts.method.as_str(),
        url: &format!("{origin}{}", uri.path()),
        body: &body,
    };
    let verified = proof
        .ok_or(Refused::Invalid)
        .and_then(|proof| device::verify_request(proof, &request, now));
    let proof = verified.map_err(|refused| match refused {
        Refused::Invalid => unauthorized("invalid_proof", "the request signature is not valid"),
        Refused::ClockSkew => unauthorized("clock_skew", "the signature time is too far from now")
            .with_context("server_time", now),
        Refused::BodyMismatch => {
            unauthorized("body_mismatch", "the body differs from the signed one")
        }
    })?;
    let (pool, owner) = mobile.owned()?;
    let first = mobile_devices::first_use(&pool, &proof.key_thumbprint, proof.proof_id).await;
    if !first.map_err(database_unavailable)? {
        return Err(unauthorized(
            "proof_reused",
            "this signature was already used",
        ));
    }
    Ok(Caller {
        pool,
        owner,
        origin,
        key: proof.key_thumbprint,
        body,
        now,
    })
}

impl Caller {
    fn empty_body(&self) -> AppResult<()> {
        match self.body.is_empty() {
            true => Ok(()),
            false => Err(invalid_request("this request takes no body")),
        }
    }

    async fn device(&self) -> AppResult<MobileDevice> {
        let found = mobile_devices::device(&self.pool, self.owner, DeviceKey::Own(&self.key)).await;
        let found = found.map_err(database_unavailable)?;
        connected(found.ok_or_else(|| {
            unauthorized("device_unknown", "this key does not belong to a device")
        })?)
    }
}

fn connected(device: MobileDevice) -> AppResult<MobileDevice> {
    match device.state {
        DeviceState::Connected => Ok(device),
        DeviceState::Revoked => Err(unauthorized("device_revoked", "this device was revoked")),
        DeviceState::Expired => Err(unauthorized(
            "device_expired",
            "this device was not used for 90 days",
        )),
    }
}

#[derive(Serialize)]
struct DeviceView {
    device_id: Uuid,
    name: String,
    linked: bool,
    connected_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

impl From<MobileDevice> for DeviceView {
    fn from(device: MobileDevice) -> Self {
        Self {
            device_id: device.device_id,
            linked: device.linked_thumbprint.is_some(),
            name: device.name,
            connected_at: device.connected_at,
            expires_at: device.expires_at,
        }
    }
}

fn device_answer(device: MobileDevice, cards: bool) -> Response {
    let body = json!({"device": DeviceView::from(device), "features": {"cards": cards}});
    Json(body).into_response()
}

fn pairing_answer(status: StatusCode, pairing: Pairing) -> Response {
    (status, Json(json!({"pairing": pairing}))).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenPairing {
    device_name: String,
    link_proof: Option<String>,
}

pub(super) async fn open_pairing(
    State(mobile): State<Mobile>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    let asked: OpenPairing = serde_json::from_slice(&caller.body)
        .map_err(|_| invalid_request("the body does not match the pairing request"))?;
    if !device::is_device_name(&asked.device_name) {
        return Err(invalid_request(
            "device_name must be 1 to 64 plain characters",
        ));
    }
    let linked = asked.link_proof.as_deref().map(|proof| {
        device::verify_link(proof, &caller.origin, &caller.key, caller.now).ok_or_else(|| {
            refusal(
                StatusCode::BAD_REQUEST,
                ErrorCode::Validation,
                "invalid_link_proof",
                "link_proof does not bind the previous key to this one",
            )
        })
    });
    let linked = linked.transpose()?;
    let asked = PairingRequest {
        key_thumbprint: &caller.key,
        linked_thumbprint: linked.as_deref(),
        device_name: &asked.device_name,
    };
    let opened = mobile_devices::open_pairing(&caller.pool, caller.owner, &asked).await;
    Ok(match opened.map_err(database_unavailable)? {
        Opened::Created(pairing) => pairing_answer(StatusCode::CREATED, pairing),
        Opened::Waiting(pairing) => pairing_answer(StatusCode::OK, pairing),
        Opened::Conflict => {
            return Err(conflict(
                "pairing_conflict",
                "this key already waits with another name or previous key",
            ));
        }
        Opened::Connected => {
            return Err(conflict(
                "device_connected",
                "this device is already connected",
            ));
        }
        Opened::KeyEnded => {
            return Err(conflict(
                "key_ended",
                "a revoked or expired key cannot connect again",
            ));
        }
        Opened::LinkInUse => return Err(link_in_use()),
        Opened::Limited { retry_after } => (
            [(header::RETRY_AFTER, retry_after.to_string())],
            refusal(
                StatusCode::TOO_MANY_REQUESTS,
                ErrorCode::Policy,
                "pairing_rate_limited",
                "too many device pairing requests; try again later",
            ),
        )
            .into_response(),
    })
}

fn link_in_use() -> AppError {
    conflict(
        "link_key_in_use",
        "the previous key belongs to another device",
    )
}

pub(super) async fn claim_pairing(
    State(mobile): State<Mobile>,
    Path(pairing_id): Path<String>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    caller.empty_body()?;
    let unknown = || {
        refusal(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "pairing_not_found",
            "this key has no such pairing request",
        )
    };
    let pairing_id = Uuid::try_parse(&pairing_id).map_err(|_| unknown())?;
    let claimed = mobile_devices::claim(&caller.pool, caller.owner, pairing_id, &caller.key).await;
    match claimed.map_err(database_unavailable)? {
        Claim::Device(device) => {
            connected(device).map(|device| device_answer(device, mobile.config.cards))
        }
        Claim::LinkInUse => Err(link_in_use()),
        Claim::Unknown => Err(unknown()),
        Claim::Unfinished(pairing) => match pairing.state {
            PairingState::Pending => Ok(pairing_answer(StatusCode::ACCEPTED, pairing)),
            PairingState::Rejected => Err(conflict(
                "pairing_rejected",
                "the owner rejected this pairing request",
            )),
            _ => Err(refusal(
                StatusCode::GONE,
                ErrorCode::Policy,
                "pairing_expired",
                "this pairing request has expired",
            )),
        },
    }
}

pub(super) async fn own_device(
    State(mobile): State<Mobile>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    caller.empty_body()?;
    let device = caller.device().await?;
    Ok(device_answer(device, mobile.config.cards))
}

fn revoked(device_id: Option<Uuid>) -> Response {
    Json(json!({"revoked": device_id.is_some(), "device_id": device_id})).into_response()
}

pub(super) async fn revoke_own_device(
    State(mobile): State<Mobile>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    caller.empty_body()?;
    let device = caller.device().await?;
    mobile_devices::revoke(&caller.pool, device.device_id)
        .await
        .map_err(database_unavailable)?;
    Ok(revoked(Some(device.device_id)))
}

fn asked_key(key: &str) -> AppResult<&str> {
    match device::is_thumbprint(key) {
        true => Ok(key),
        false => Err(invalid_request("the key thumbprint is not valid")),
    }
}

pub(super) async fn relay_key(
    State(mobile): State<Mobile>,
    Path(key): Path<String>,
) -> AppResult<Response> {
    let key = DeviceKey::Linked(asked_key(&key)?);
    let (pool, owner) = mobile.owned()?;
    let found = mobile_devices::device(&pool, owner, key).await;
    let found = found.map_err(database_unavailable)?;
    let (label, allow) = match found.as_ref().map(|device| device.state) {
        None => ("unlinked", !mobile.config.link_required),
        Some(DeviceState::Connected) => ("linked", true),
        Some(DeviceState::Revoked) => ("revoked", false),
        Some(DeviceState::Expired) => ("expired", false),
    };
    let device_id = found.map(|device| device.device_id);
    Ok(Json(json!({"allow": allow, "state": label, "device_id": device_id})).into_response())
}

pub(super) async fn relay_revocations(State(mobile): State<Mobile>) -> AppResult<Response> {
    let (pool, owner) = mobile.owned()?;
    let devices = mobile_devices::devices(&pool, owner).await;
    let (linked, ended): (Vec<_>, Vec<_>) = devices
        .map_err(database_unavailable)?
        .into_iter()
        .filter_map(|device| Some((device.state, device.linked_thumbprint?)))
        .partition(|(state, _)| *state == DeviceState::Connected);
    let keys = |held: Vec<(DeviceState, String)>| -> Vec<String> {
        held.into_iter().map(|(_, key)| key).collect()
    };
    Ok(Json(json!({
        "link_required": mobile.config.link_required,
        "linked": keys(linked),
        "ended": keys(ended),
    }))
    .into_response())
}

pub(super) async fn relay_revoke(
    State(mobile): State<Mobile>,
    Path(key): Path<String>,
) -> AppResult<Response> {
    let key = asked_key(&key)?;
    let (pool, _) = mobile.owned()?;
    let ended = mobile_devices::revoke_linked(&pool, key).await;
    Ok(revoked(ended.map_err(database_unavailable)?))
}

pub(super) async fn list_devices(
    State(dashboard): State<DashboardState>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let owner = require_owner(&dashboard, &headers).await?;
    let listed = connected_devices(&dashboard).await;
    Ok(owner.answer(listed.map(|devices| Json(json!({"devices": devices})))))
}

async fn connected_devices(dashboard: &DashboardState) -> AppResult<Vec<DeviceView>> {
    let owner = configured_owner(dashboard)?;
    let devices = mobile_devices::devices(dashboard.pool()?, owner).await;
    Ok(devices
        .map_err(database_unavailable)?
        .into_iter()
        .filter(|device| device.state == DeviceState::Connected)
        .map(DeviceView::from)
        .collect())
}

pub(super) async fn revoke_device(
    State(dashboard): State<DashboardState>,
    Extension(origin): Extension<OriginRule>,
    Path(device_id): Path<Uuid>,
    headers: HeaderMap,
) -> AppResult<Response> {
    same_origin(&origin, &headers)?;
    let owner = require_owner(&dashboard, &headers).await?;
    let known = mobile_devices::revoke(dashboard.pool()?, device_id).await;
    let known = known.map_err(database_unavailable)?;
    Ok(owner.answer(revoked(known.then_some(device_id))))
}
