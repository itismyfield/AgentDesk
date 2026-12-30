use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::{
    Json,
    extract::{ConnectInfo, Request},
    http::StatusCode,
};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::dispatched_sessions::termination::KillExecution;
use crate::services::session_forwarding::{
    self as forwarding, ForwardCallerContext, ForwardResolution,
};
use forwarding::trusted_target::FORWARD_TIMEOUT_SECS;

pub const CLI_MEDIA: &str = "application/vnd.agentdesk.force-kill.v1";
pub const FORWARD_MEDIA: &str = "application/vnd.agentdesk.force-kill.forward.v1";

type Reply = (StatusCode, Json<Value>);
static BOOT: OnceLock<Arc<Authority>> = OnceLock::new();

pub struct Authority {
    instance: String,
    boot: String,
    issuer: Option<Ed25519KeyPair>,
    consumed: Mutex<HashMap<uuid::Uuid, i64>>,
}

pub(super) fn initialize(instance: &str, full: bool) {
    BOOT.get_or_init(|| {
        Authority::new(
            instance,
            crate::services::process_boot::initialize().id.clone(),
            full,
        )
    });
}

pub(super) fn current() -> Option<Arc<Authority>> {
    BOOT.get().cloned()
}

impl Authority {
    fn new(instance: &str, boot: String, full: bool) -> Arc<Self> {
        let issuer = full
            .then(|| {
                let doc = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).ok()?;
                Ed25519KeyPair::from_pkcs8(doc.as_ref()).ok()
            })
            .flatten();
        Arc::new(Self {
            instance: instance.into(),
            boot,
            issuer,
            consumed: Mutex::default(),
        })
    }

    fn consume(&self, id: uuid::Uuid, issued_ms: i64, now: i64) -> Result<(), Reply> {
        let expires = issued_ms.saturating_add(FORWARD_TIMEOUT_SECS as i64 * 1000);
        if issued_ms > now.saturating_add(5_000) || expires <= now {
            return Err(denied());
        }
        let mut consumed = self.consumed.lock().map_err(|_| denied())?;
        consumed.retain(|_, deadline| *deadline > now);
        let std::collections::hash_map::Entry::Vacant(slot) = consumed.entry(id) else {
            return Err(denied());
        };
        slot.insert(expires);
        Ok(())
    }

    pub(super) fn publish(&self, instance: &str, capabilities: &mut Value) {
        if self.instance == instance {
            let build = &mut capabilities["running_build"];
            build["boot_id"] = json!(self.boot);
            build["force_kill_v1"] = json!({
                "receive": true,
                "full_key": self.issuer.as_ref().map(|key| hex::encode(key.public_key().as_ref()))
            });
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn register_for_test(
        pool: &PgPool,
        instance: &str,
        full: bool,
        capabilities: Value,
    ) -> Arc<Self> {
        use crate::config::ClusterRole;
        let boot = Self::new(instance, uuid::Uuid::new_v4().to_string(), full);
        let role = if full {
            ClusterRole::Hub
        } else {
            ClusterRole::Runner
        };
        super::registration::register(
            pool,
            super::WorkerNodeRegistration {
                instance_id: instance,
                hostname: instance,
                pid: std::process::id() as i32,
                configured_role: role,
                effective_role: role,
                labels: &json!([]),
                capabilities: &capabilities,
                registering: true,
            },
            Some(&boot),
        )
        .await
        .unwrap();
        boot
    }
}

#[derive(Deserialize, Serialize, Clone)]
pub struct ForceKillOptions {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    operation: String,
    issuer: String,
    issuer_boot: String,
    receiver_boot: String,
    execution: KillExecution,
    options: ForceKillOptions,
    issued_ms: i64,
    request_id: uuid::Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    scope: Scope,
    signature: String,
}

pub struct LegacyPermit {
    authority: Arc<Authority>,
    request: PermitRequest,
}

enum PermitRequest {
    Loopback(ForceKillOptions),
    Forwarded(Box<Scope>),
}

fn denied() -> Reply {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error":"verified Full force-kill required"})),
    )
}

pub fn changed() -> Reply {
    (
        StatusCode::CONFLICT,
        Json(json!({"error":"session execution unavailable or changed"})),
    )
}

async fn registered(
    state: &ForwardCallerContext,
    instance: &str,
) -> Option<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT capabilities #>> '{running_build,boot_id}',
        capabilities #>> '{running_build,force_kill_v1,full_key}'
        FROM worker_nodes WHERE instance_id=$1 AND status='online'
        AND capabilities #> '{running_build,force_kill_v1,receive}' = 'true'::jsonb
        AND last_heartbeat_at >= NOW() - ($2::BIGINT * INTERVAL '1 second')",
    )
    .bind(instance)
    .bind(state.config.cluster.lease_ttl_secs.max(1) as i64)
    .fetch_one(state.pg_pool.as_ref()?)
    .await
    .ok()
}

fn bearer(state: &ForwardCallerContext, headers: &axum::http::HeaderMap) -> bool {
    let expected = state
        .config
        .server
        .auth_token
        .as_deref()
        .filter(|t| !t.is_empty());
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    expected
        .zip(given)
        .is_some_and(|(a, b)| crate::utils::auth::constant_time_token_eq(a, b))
}

impl LegacyPermit {
    pub async fn authorize(
        state: &ForwardCallerContext,
        key: &str,
        request: Request,
    ) -> Result<Self, Reply> {
        let (parts, body) = request.into_parts();
        let authority = parts
            .extensions
            .get::<Arc<Authority>>()
            .cloned()
            .or_else(current)
            .ok_or_else(denied)?;
        if state.cluster_instance_id.as_deref() != Some(authority.instance.as_str()) {
            return Err(denied());
        }
        let headers = &parts.headers;
        let media = headers.get("content-type").and_then(|v| v.to_str().ok());
        let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
            .await
            .map_err(|_| denied())?;
        let request = match media {
            Some(CLI_MEDIA) => {
                let peer = parts.extensions.get::<ConnectInfo<std::net::SocketAddr>>();
                if !peer.is_some_and(|p| p.0.ip().to_canonical().is_loopback())
                    || authority.issuer.is_none()
                    || !state.config.cluster.runtime_profile.is_full()
                    || [
                        "forwarded",
                        "x-forwarded-for",
                        "x-agentdesk-forwarded-by",
                        "x-agentdesk-session-owner",
                        "origin",
                    ]
                    .iter()
                    .any(|name| headers.contains_key(*name))
                {
                    return Err(denied());
                }
                PermitRequest::Loopback(serde_json::from_slice(&bytes).map_err(|_| denied())?)
            }
            Some(FORWARD_MEDIA) if bearer(state, headers) => {
                let Signed { scope, signature } =
                    serde_json::from_slice(&bytes).map_err(|_| denied())?;
                let owner = authority.instance.as_str();
                if scope.operation != FORWARD_MEDIA
                    || scope.issuer == owner
                    || forwarding::forwarded_by(headers) != Some(scope.issuer.as_str())
                    || forwarding::forwarded_session_owner(headers) != Some(owner)
                    || scope.execution.execution_node.as_deref() != Some(owner)
                    || scope.execution.primary != key
                    || scope.receiver_boot != authority.boot
                {
                    return Err(denied());
                }
                let (issuer_boot, public) =
                    registered(state, &scope.issuer).await.ok_or_else(denied)?;
                if issuer_boot != scope.issuer_boot
                    || registered(state, owner).await.ok_or_else(denied)?.0 != authority.boot
                {
                    return Err(denied());
                }
                let public = hex::decode(public.ok_or_else(denied)?).map_err(|_| denied())?;
                let signature = hex::decode(signature).map_err(|_| denied())?;
                UnparsedPublicKey::new(&ED25519, public)
                    .verify(
                        &serde_json::to_vec(&scope).map_err(|_| denied())?,
                        &signature,
                    )
                    .map_err(|_| denied())?;
                authority.consume(
                    scope.request_id,
                    scope.issued_ms,
                    chrono::Utc::now().timestamp_millis(),
                )?;
                PermitRequest::Forwarded(Box::new(scope))
            }
            _ => return Err(denied()),
        };
        Ok(Self { authority, request })
    }

    pub fn options(&self) -> &ForceKillOptions {
        match &self.request {
            PermitRequest::Loopback(options) => options,
            PermitRequest::Forwarded(scope) => &scope.options,
        }
    }

    pub async fn route(
        &self,
        state: &ForwardCallerContext,
        execution: &KillExecution,
        pool: &PgPool,
        caller: &forwarding::AuditCaller,
    ) -> Result<(), Reply> {
        if !execution.active() {
            return Err(changed());
        }
        if let PermitRequest::Forwarded(scope) = &self.request {
            return if scope.execution == *execution {
                Ok(())
            } else {
                Err(changed())
            };
        }
        let origin = &self.authority;
        let Some(owner) = execution.execution_node.as_deref() else {
            return if origin.instance == "single-node" && !state.config.cluster.enabled {
                Ok(())
            } else {
                Err(changed())
            };
        };
        let issuer = origin.issuer.as_ref().ok_or_else(denied)?;
        if origin.instance == "single-node"
            && owner == origin.instance
            && !state.config.cluster.enabled
        {
            return Ok(());
        }
        let (boot, key) = registered(state, &origin.instance)
            .await
            .ok_or_else(denied)?;
        if boot != origin.boot || key != Some(hex::encode(issuer.public_key().as_ref())) {
            return Err(denied());
        }
        if owner == origin.instance {
            return Ok(());
        }
        if state
            .config
            .server
            .auth_token
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Err(denied());
        }
        let target = match forwarding::resolve_forward_target(state, Some(owner), pool).await {
            ForwardResolution::Forward(target) => target,
            ForwardResolution::Unavailable { status, body } => return Err((status, Json(body))),
            ForwardResolution::Local => return Err(changed()),
        };
        let (receiver_boot, _) = registered(state, owner).await.ok_or_else(denied)?;
        let endpoint = format!(
            "/api/sessions/{}/force-kill",
            forwarding::encode_path_segment(&execution.primary)
        );
        let request =
            forwarding::trusted_request(state, &target, reqwest::Method::POST, &endpoint)?;
        let scope = Scope {
            operation: FORWARD_MEDIA.into(),
            issuer: origin.instance.clone(),
            issuer_boot: boot,
            receiver_boot,
            execution: execution.clone(),
            options: self.options().clone(),
            issued_ms: chrono::Utc::now().timestamp_millis(),
            request_id: uuid::Uuid::new_v4(),
        };
        let signature = hex::encode(
            issuer
                .sign(&serde_json::to_vec(&scope).map_err(|_| denied())?)
                .as_ref(),
        );
        let request = caller
            .forward(request)
            .header("content-type", FORWARD_MEDIA)
            .json(&Signed { scope, signature });
        Err(forwarding::forward_json_response(request, "force-kill", &target).await)
    }
}

#[test]
fn forwarded_force_kill_allows_five_seconds_skew_without_shortening_replay_protection() {
    let authority = Authority::new("owner", "boot".into(), false);
    let id = uuid::Uuid::new_v4();
    let issued = 50_000;
    let expires = issued + FORWARD_TIMEOUT_SECS as i64 * 1000;
    assert!(authority.consume(id, issued, issued - 5_001).is_err());
    authority.consume(id, issued, issued - 5_000).unwrap();
    assert!(authority.consume(id, issued, issued).is_err());
    authority
        .consume(uuid::Uuid::new_v4(), expires - 1, expires - 1)
        .unwrap();
    assert!(authority.consume(id, issued, expires - 1).is_err());
    assert!(
        authority
            .consume(uuid::Uuid::new_v4(), issued, expires)
            .is_err()
    );
}
