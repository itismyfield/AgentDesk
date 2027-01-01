use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, MatchedPath, Path, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use adk_mobile::services::mobile::device;

use super::request_actor::{
    DashboardState, DeviceUser, OriginRule, Signature, connected, device_user, require_owner,
    same_origin,
};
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
pub(super) const SOCKET: &str = "/ws";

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

    fn origin(&self) -> Option<&str> {
        self.config.public_origin.as_deref()
    }

    fn owned(&self) -> AppResult<(PgPool, u64)> {
        let owner = configured_owner(&self.dashboard)?;
        Ok((self.dashboard.pool()?.clone(), owner))
    }
}

fn invalid_request(message: &str) -> AppError {
    let status = StatusCode::BAD_REQUEST;
    refusal(status, ErrorCode::Validation, "invalid_request", message)
}

fn conflict(reason: &str, message: &str) -> AppError {
    AppError::conflict(message).with_context("reason", reason)
}

fn empty_body(body: &Bytes) -> AppResult<()> {
    match body.is_empty() {
        true => Ok(()),
        false => Err(invalid_request("this request takes no body")),
    }
}

struct NewPhone {
    pool: PgPool,
    owner: u64,
    signed: Signature,
}

async fn new_phone(mobile: &Mobile, request: Request) -> AppResult<NewPhone> {
    let (parts, body) = request.into_parts();
    let signed = Signature::read(mobile.origin(), &parts, body, BODY_LIMIT).await?;
    let (pool, owner) = mobile.owned()?;
    signed.spend(&pool).await?;
    Ok(NewPhone {
        pool,
        owner,
        signed,
    })
}

pub(super) struct Phone {
    pool: PgPool,
    owner: u64,
    device: MobileDevice,
    body: Bytes,
}

impl Phone {
    async fn admitted(mobile: &Mobile, request: Request, limit: usize) -> Result<Self, Response> {
        let (parts, body) = request.into_parts();
        let signed = Signature::read(mobile.origin(), &parts, body, limit).await;
        let signed = signed.map_err(IntoResponse::into_response)?;
        let (pool, owner) = mobile.owned().map_err(IntoResponse::into_response)?;
        let device = signed.admitted(&pool, owner).await?;
        Ok(Self {
            pool,
            owner,
            device,
            body: signed.body,
        })
    }

    async fn renewed(mut self) -> Result<Self, Response> {
        let device = mobile_devices::renewed(&self.pool, self.device).await;
        self.device = device.map_err(|error| database_unavailable(error).into_response())?;
        Ok(self)
    }
}

impl FromRequest<Mobile> for Phone {
    type Rejection = Response;

    async fn from_request(request: Request, mobile: &Mobile) -> Result<Self, Response> {
        let phone = Self::admitted(mobile, request, BODY_LIMIT).await?;
        phone.renewed().await
    }
}

pub(super) fn route_not_allowed() -> AppError {
    refusal(
        StatusCode::FORBIDDEN,
        ErrorCode::Policy,
        "device_route_not_allowed",
        "a connected device may not use this address",
    )
}

pub(super) async fn device_gate(
    State(mobile): State<Mobile>,
    request: Request,
    next: Next,
) -> Response {
    let route = request.extensions().get::<MatchedPath>();
    if request.method() == Method::GET && route.is_some_and(|route| route.as_str() == SOCKET) {
        return next.run(request).await;
    }
    match device_request(&mobile, request).await {
        Ok(request) => next.run(request).await,
        Err(refused) => refused,
    }
}

async fn device_request(mobile: &Mobile, request: Request) -> Result<Request, Response> {
    let (mut parts, body) = request.into_parts();
    let signed = Signature::read(mobile.origin(), &parts, body, BODY_LIMIT).await;
    let signed = signed.map_err(IntoResponse::into_response)?;
    let (pool, owner) = mobile.owned().map_err(IntoResponse::into_response)?;
    let device = signed.device(&pool, owner).await?;
    let mut names = parts.headers.keys();
    if parts.method == Method::HEAD || names.any(|name| name.as_str().starts_with("x-agentdesk-")) {
        return Err(route_not_allowed().into_response());
    }
    let device = DeviceUser(device.device_id);
    let user = device_user(&mobile.dashboard, device).await;
    if user.map_err(IntoResponse::into_response)?.is_none() {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            ErrorCode::Policy,
            "owner_required",
            "only the owner's device may use this address",
        )
        .into_response());
    }
    parts.extensions.insert(device);
    Ok(Request::from_parts(parts, Body::from(signed.body)))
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

fn device_answer(device: MobileDevice, config: &MobileConfig) -> Response {
    let features = json!({"cards": config.cards, "signed_query": true, "access": config.access});
    let body = json!({"device": DeviceView::from(device), "features": features});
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
    let caller = new_phone(&mobile, request).await?;
    let signed = &caller.signed;
    let asked: OpenPairing = serde_json::from_slice(&signed.body)
        .map_err(|_| invalid_request("the body does not match the pairing request"))?;
    if !device::is_device_name(&asked.device_name) {
        return Err(invalid_request(
            "device_name must be 1 to 64 plain characters",
        ));
    }
    let linked = asked.link_proof.as_deref().map(|proof| {
        device::verify_link(proof, &signed.origin, &signed.key, signed.now).ok_or_else(|| {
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
        key_thumbprint: &signed.key,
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
    let caller = new_phone(&mobile, request).await?;
    empty_body(&caller.signed.body)?;
    let unknown = || {
        refusal(
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "pairing_not_found",
            "this key has no such pairing request",
        )
    };
    let pairing_id = Uuid::try_parse(&pairing_id).map_err(|_| unknown())?;
    let claimed =
        mobile_devices::claim(&caller.pool, caller.owner, pairing_id, &caller.signed.key).await;
    match claimed.map_err(database_unavailable)? {
        Claim::Device(device) => {
            connected(device).map(|device| device_answer(device, &mobile.config))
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

pub(super) async fn own_device(State(mobile): State<Mobile>, phone: Phone) -> AppResult<Response> {
    empty_body(&phone.body)?;
    Ok(device_answer(phone.device, &mobile.config))
}

fn revoked(device_id: Option<Uuid>) -> Response {
    Json(json!({"revoked": device_id.is_some(), "device_id": device_id})).into_response()
}

pub(super) async fn revoke_own_device(phone: Phone) -> AppResult<Response> {
    empty_body(&phone.body)?;
    let device = phone.device;
    mobile_devices::revoke(&phone.pool, device.device_id)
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
