mod auth;
pub(crate) mod events;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::AppState;
use crate::config::remote_agents;
use adk_runtime::services::remote_agent_mailbox::{self as mailbox, Access, subscriptions};

const PROTOCOL: &str = "2025-03-26";
const EVENT: &str = "request.created";
const READ_TOOL: &str = "read_remote_request";
const REPLY_TOOL: &str = "reply_remote_request";
static SUBSCRIPTIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn metadata() -> Response {
    let Some(oauth) = remote_agents::current().and_then(|config| config.oauth.as_ref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(json!({
        "resource": oauth.resource,
        "authorization_servers": [oauth.issuer],
        "scopes_supported": auth::SCOPES
    }))
    .into_response()
}

#[derive(Deserialize)]
struct Call {
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

struct Fault(i32, &'static str, Option<&'static str>);

const PARAMS: Fault = Fault(-32602, "Invalid params", None);
const STORAGE: Fault = Fault(-32603, "Mailbox unavailable", None);
const METHOD: Fault = Fault(-32601, "Method not found", None);

impl From<mailbox::Error> for Fault {
    fn from(error: mailbox::Error) -> Self {
        match error {
            mailbox::Error::InvalidInput => PARAMS,
            mailbox::Error::Denied => Fault(-32004, "Request unavailable", None),
            mailbox::Error::Expired => Fault(-32005, "Request expired", None),
            mailbox::Error::Conflict => Fault(-32009, "Conflicting reply", None),
            mailbox::Error::Storage => STORAGE,
        }
    }
}

fn response(id: Value, result: Result<Value, Fault>) -> Response {
    let envelope = match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(Fault(code, message, Some(reason))) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message, "data": {"reason": reason}}})
        }
        Err(Fault(code, message, None)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    };
    ([(header::CACHE_CONTROL, "no-store")], Json(envelope)).into_response()
}

pub(super) async fn handle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(raw): Json<Value>,
) -> Response {
    let Some(config) = remote_agents::current().filter(|config| !config.peers.is_empty()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(token) = auth::bearer(&headers) else {
        return auth::challenge(config, None);
    };
    let granted = match auth::check(token, config).await {
        Ok(granted) => granted,
        Err(StatusCode::UNAUTHORIZED) => return auth::challenge(config, None),
        Err(status) => return status.into_response(),
    };
    let Ok(Call {
        jsonrpc,
        id,
        method,
        params,
    }) = serde_json::from_value(raw)
    else {
        return response(Value::Null, Err(Fault(-32600, "Invalid request", None)));
    };
    if jsonrpc != "2.0" {
        return response(Value::Null, Err(Fault(-32600, "Invalid request", None)));
    }
    if method == "notifications/initialized" && id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }
    let Some(id) = id.filter(|value| value.is_string() || value.is_number()) else {
        return response(Value::Null, Err(Fault(-32600, "Invalid id", None)));
    };
    let scope = match method.as_str() {
        "events/list" | "events/subscribe" | "events/unsubscribe" => Some(auth::SUBSCRIBE),
        "tools/call" => match params.get("name").and_then(Value::as_str) {
            Some(READ_TOOL) => Some(auth::READ),
            Some(REPLY_TOOL) => Some(auth::REPLY),
            _ => None,
        },
        _ => None,
    };
    if let Some(scope) = scope.filter(|scope| !granted.has(scope)) {
        return auth::challenge(config, Some(scope));
    }
    let pool = state.pg_pool_ref();
    response(
        id,
        match method.as_str() {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL, "capabilities": {"events": {}, "tools": {}},
                "serverInfo": {"name": "agentdesk-remote-mailbox", "version": env!("CARGO_PKG_VERSION")}
            })),
            "ping" => Ok(json!({})),
            "events/list" => Ok(event_catalog(&granted.peer.mailbox_id)),
            "events/subscribe" => subscribe(&granted, token, params).await,
            "events/unsubscribe" => unsubscribe(&granted, params).await,
            "tools/list" => Ok(tool_catalog(&granted)),
            "tools/call" => tool_call(pool, &granted, params).await,
            _ => Err(METHOD),
        },
    )
}

fn event_catalog(mailbox: &str) -> Value {
    json!({"events": [{
        "name": EVENT, "description": "A new request arrived for this mailbox",
        "delivery": ["webhook"],
        "inputSchema": {"type":"object","properties":{"mailbox_id":{"type":"string","const": mailbox}},
            "required":["mailbox_id"],"additionalProperties":false},
        "payloadSchema": {"type":"object","properties":{"request_id":{"type":"string","format":"uuid"}},
            "required":["request_id"],"additionalProperties":false}
    }]})
}

fn tool_catalog(granted: &auth::Granted) -> Value {
    let mut tools = Vec::new();
    if granted.has(auth::READ) {
        tools.push(json!({"name":READ_TOOL, "description":"Read one authorized request",
            "annotations":{"readOnlyHint":true,"openWorldHint":false},
            "securitySchemes":[{"type":"oauth2","scopes":[auth::READ]}],
            "_meta":{"securitySchemes":[{"type":"oauth2","scopes":[auth::READ]}]},
            "inputSchema":{"type":"object","properties":{"request_id":{"type":"string","format":"uuid"}},
                "required":["request_id"],"additionalProperties":false}}));
    }
    if granted.has(auth::REPLY) {
        tools.push(json!({"name":REPLY_TOOL,"description":"Submit reply text for one authorized request",
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},
            "securitySchemes":[{"type":"oauth2","scopes":[auth::REPLY]}],
            "_meta":{"securitySchemes":[{"type":"oauth2","scopes":[auth::REPLY]}]},
            "inputSchema":{"type":"object","properties":{"request_id":{"type":"string","format":"uuid"},
                "text":{"type":"string","minLength":1,"maxLength":1600}},
                "required":["request_id","text"],"additionalProperties":false}}));
    }
    json!({"tools": tools})
}

async fn tool_call(
    pool: Option<&sqlx::PgPool>,
    granted: &auth::Granted,
    params: Value,
) -> Result<Value, Fault> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Tool {
        name: String,
        arguments: Value,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Read {
        request_id: Uuid,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        request_id: Uuid,
        text: String,
    }
    let pool = pool.ok_or(STORAGE)?;
    let access = Access {
        peer_identity: &granted.identity,
        mailbox_id: &granted.peer.mailbox_id,
        expires_at: granted.expires_at,
    };
    let Tool { name, arguments } = serde_json::from_value(params).map_err(|_| PARAMS)?;
    let result = match name.as_str() {
        READ_TOOL => {
            let Read { request_id } = serde_json::from_value(arguments).map_err(|_| PARAMS)?;
            serde_json::to_value(mailbox::read(pool, request_id, access).await?)
                .map_err(|_| STORAGE)?
        }
        REPLY_TOOL => {
            let Reply { request_id, text } =
                serde_json::from_value(arguments).map_err(|_| PARAMS)?;
            mailbox::reply(pool, request_id, access, &text).await?;
            json!({"accepted": true, "request_id": request_id})
        }
        _ => return Err(METHOD),
    };
    Ok(json!({"content":[{"type":"text","text":result.to_string()}],"structuredContent":result}))
}

pub(crate) async fn authorized_subscription(
    config: &'static remote_agents::RemoteAgentsConfig,
    subscription: &subscriptions::Subscription,
) -> Result<bool, ()> {
    match auth::check(&subscription.token, config).await {
        Ok(granted) => Ok(granted.identity == subscription.peer_identity
            && granted.peer.home_node == subscription.home_node
            && granted.has(auth::SUBSCRIBE)),
        Err(StatusCode::UNAUTHORIZED) => Ok(false),
        Err(_) => Err(()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subscribe {
    name: String,
    arguments: Filter,
    delivery: Webhook,
    cursor: Option<Value>,
    #[serde(rename = "ttlMs")]
    ttl_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    mailbox_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Webhook {
    mode: String,
    url: String,
    secret: String,
}

async fn subscribe(granted: &auth::Granted, token: &str, params: Value) -> Result<Value, Fault> {
    let Subscribe {
        name,
        arguments,
        delivery,
        cursor,
        ttl_ms,
    } = serde_json::from_value(params).map_err(|_| PARAMS)?;
    let host = granted.peer.callback_host.as_str();
    if name != EVENT
        || arguments.mailbox_id != granted.peer.mailbox_id
        || delivery.mode != "webhook"
        || cursor.is_some()
        || events::destination(&delivery.url, host).is_none()
        || events::signing_key(&delivery.secret).is_none()
    {
        return Err(PARAMS);
    }
    let home = home(granted)?;
    let lock = SUBSCRIPTIONS.lock().await;
    let now = chrono::Utc::now().timestamp();
    let lifetime = ttl_ms.map_or(3_600, |duration| (duration / 1_000).clamp(1, 3_600)) as i64;
    let expires_at = granted.expires_at.timestamp().min(now + lifetime);
    let id = subscription_id(granted, &delivery.url)?;
    let prior = subscriptions::load(&granted.identity, home)
        .map_err(|_| STORAGE)?
        .filter(|prior| prior.id == id);
    let unchanged = |prior: &subscriptions::Subscription| {
        bool::from(prior.secret.as_bytes().ct_eq(delivery.secret.as_bytes()))
    };
    let recently_verified = prior
        .as_ref()
        .filter(|prior| unchanged(prior) && now - prior.verified_at <= 300);
    let (previous_secret, rotation_until) = prior.as_ref().map_or((None, 0), |prior| {
        if unchanged(prior) {
            (
                prior
                    .previous_secret
                    .clone()
                    .filter(|_| prior.rotation_until > now),
                prior.rotation_until,
            )
        } else {
            (Some(prior.secret.clone()), expires_at.min(now + 300))
        }
    });
    let subscription = subscriptions::Subscription {
        id,
        peer_identity: granted.identity.clone(),
        home_node: home.to_string(),
        url: delivery.url,
        secret: delivery.secret,
        token: token.to_string(),
        previous_secret,
        rotation_until,
        verified_at: recently_verified.map_or(now, |prior| prior.verified_at),
        expires_at,
    };
    if recently_verified.is_none() {
        events::verify(&subscription, host)
            .await
            .map_err(|error| Fault(-32015, "CallbackEndpointError", Some(error.reason())))?;
    }
    if expires_at <= chrono::Utc::now().timestamp() {
        return Err(Fault(-32004, "Authorization expired", None));
    }
    subscriptions::store(&granted.identity, Some(&subscription)).map_err(|_| STORAGE)?;
    drop(lock);
    let refresh_before = chrono::DateTime::from_timestamp(expires_at, 0).ok_or(STORAGE)?;
    Ok(
        json!({"id":subscription.id,"refreshBefore":refresh_before.to_rfc3339(),"cursor":null,"truncated":false}),
    )
}

fn subscription_id(granted: &auth::Granted, url: &str) -> Result<String, Fault> {
    let identity = serde_json::to_vec(&(&granted.identity, url, EVENT, &granted.peer.mailbox_id))
        .map_err(|_| PARAMS)?;
    Ok(format!("sub_{}", blake3::hash(&identity).to_hex()))
}

async fn unsubscribe(granted: &auth::Granted, params: Value) -> Result<Value, Fault> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Unsubscribe {
        name: String,
        arguments: Filter,
        delivery: Destination,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Destination {
        mode: String,
        url: String,
    }
    let Unsubscribe {
        name,
        arguments,
        delivery,
    } = serde_json::from_value(params).map_err(|_| PARAMS)?;
    if name != EVENT
        || arguments.mailbox_id != granted.peer.mailbox_id
        || delivery.mode != "webhook"
        || events::destination(&delivery.url, &granted.peer.callback_host).is_none()
    {
        return Err(PARAMS);
    }
    let id = subscription_id(granted, &delivery.url)?;
    let home = home(granted)?;
    let lock = SUBSCRIPTIONS.lock().await;
    if subscriptions::load(&granted.identity, home)
        .map_err(|_| STORAGE)?
        .is_some_and(|subscription| subscription.id == id)
    {
        subscriptions::store(&granted.identity, None).map_err(|_| STORAGE)?;
    }
    drop(lock);
    Ok(json!({}))
}

fn home(granted: &auth::Granted) -> Result<&str, Fault> {
    remote_agents::local_node()
        .filter(|node| *node == granted.peer.home_node)
        .ok_or(Fault(-32004, "Mailbox is not available on this host", None))
}
