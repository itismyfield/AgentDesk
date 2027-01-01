use std::collections::BTreeMap;

use crate::api_caller_observability::DashboardAction;
use crate::domain::ids::{ChannelId, MessageId};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, Method, StatusCode, request::Parts},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AppState;
use super::respond::{self, Reply, error as refusal, present};
use crate::db::global_stop;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::automation::list::{
    Automations, Filter, Kind, LiveInput, LiveInputKind, Viewer, forbidden,
};
use crate::services::automation::stop::{InputStop, Scope, Stopped};
use crate::services::chat::actions::waiting_owner::{WaitingCall, ask_owner};
use crate::services::chat::status::{HealthRegistry, waiting_inputs::WaitingInputsError};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, forward_json_response, load_cancel_turn_session,
    resolve_forward_target, trusted_request,
};
use crate::services::turn_orchestrator::{FENCED_EXECUTION, QueuedCancelTarget};

#[derive(Debug, Default, Deserialize)]
pub struct WaitingInputsQuery {
    pub provider: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelWaitingInputsBody {
    #[serde(default, deserialize_with = "present")]
    pub message_id: Option<Value>,
    pub provider: Option<String>,
}

fn runtime_error(error: WaitingInputsError) -> Reply {
    match error {
        WaitingInputsError::Ambiguous(providers) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "several providers hold waiting inputs for this channel; name one with provider",
                "providers": providers,
            })),
        ),
        WaitingInputsError::RuntimeConflict(provider) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "several runtimes of this provider claim the channel",
                "provider": provider,
            })),
        ),
        WaitingInputsError::Unreadable(error) => refusal(StatusCode::SERVICE_UNAVAILABLE, error),
    }
}

async fn ask_channel_owner(
    state: &AppState,
    registry: &HealthRegistry,
    headers: &HeaderMap,
    channel: ChannelId,
    provider: Option<&str>,
    call: WaitingCall<'_>,
) -> Result<Option<Reply>, String> {
    let context = ForwardCallerContext::from(state);
    let Some(pool) = &context.pg_pool else {
        return Ok(None);
    };
    let provider = if let Some(provider) = provider {
        provider.to_owned()
    } else {
        let active = load_cancel_turn_session(pool, &channel.to_string()).await;
        let active = active.map_err(|error| error.to_string())?;
        if let Some(provider) = active.and_then(|session| session.provider_name) {
            provider
        } else if let Ok((_, shared)) = registry.channel_runtime(channel, None).await {
            shared.provider.as_str().to_owned()
        } else {
            return Ok(None);
        }
    };
    let answer = ask_owner(&context, headers, channel, &provider, call).await?;
    Ok(answer.map(|(status, body)| (status, Json(body))))
}

fn owner_unknown(channel: ChannelId, error: &str) -> Reply {
    tracing::warn!(%channel, %error, "queued-input owner lookup failed");
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "channel owner lookup unavailable",
    )
}

pub async fn list_queued_inputs(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    Query(query): Query<WaitingInputsQuery>,
    headers: HeaderMap,
) -> Result<Reply, Reply> {
    let channel_id = respond::channel_id(&channel_id)?;
    let registry = super::channel_registry(&state)?;
    let provider = query.provider.as_deref();
    let call = WaitingCall::List;
    let owner = ask_channel_owner(&state, registry, &headers, channel_id, provider, call).await;
    if let Ok(Some(answer)) = owner {
        return Ok(answer);
    }
    let waiting = registry.waiting_inputs(channel_id, provider).await;
    let (provider, inputs) = waiting.map_err(runtime_error)?;
    if let Err(error) = owner
        && inputs.is_empty()
    {
        return Err(owner_unknown(channel_id, &error));
    }
    Ok(respond::ok(json!({
        "channel_id": channel_id.get().to_string(),
        "provider": provider,
        "count": inputs.len(),
        "inputs": inputs,
    })))
}

pub async fn cancel_queued_inputs(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Reply, Reply> {
    let body: CancelWaitingInputsBody = if body.iter().all(u8::is_ascii_whitespace) {
        CancelWaitingInputsBody::default()
    } else {
        serde_json::from_slice(&body).map_err(respond::invalid_body)?
    };
    let channel_id = respond::channel_id(&channel_id)?;
    let registry = super::channel_registry(&state)?;
    let message = body
        .message_id
        .map(|raw| {
            let id = match raw {
                Value::String(text) => text.trim().parse::<u64>().ok(),
                other => other.as_u64(),
            };
            id.filter(|id| *id != 0)
                .map(MessageId::new)
                .ok_or_else(|| refusal(StatusCode::BAD_REQUEST, "invalid message_id"))
        })
        .transpose()?;
    let provider = body.provider.as_deref();
    let mut request = json!({});
    if let Some(message) = message {
        request["message_id"] = json!(message.to_string());
    }
    if let Some(provider) = provider {
        request["provider"] = json!(provider);
    }
    let call = WaitingCall::Cancel(&request);
    let owner = ask_channel_owner(&state, registry, &headers, channel_id, provider, call).await;
    if let Ok(Some(answer)) = owner {
        return Ok(answer);
    }
    let answer = cancel_here(registry, channel_id, provider, message).await?;
    match owner {
        Err(error) if answer.1["outcome"] == "not_waiting" => {
            Err(owner_unknown(channel_id, &error))
        }
        _ => Ok(answer),
    }
}

async fn cancel_here(
    registry: &HealthRegistry,
    channel_id: ChannelId,
    provider: Option<&str>,
    message: Option<MessageId>,
) -> Result<Reply, Reply> {
    let cancelled = registry
        .cancel_waiting_inputs(
            channel_id,
            provider,
            message.map(QueuedCancelTarget::SingleSelection),
        )
        .await;
    let report = cancelled.map_err(runtime_error)?;
    let status = match report.error {
        Some(_) => StatusCode::INTERNAL_SERVER_ERROR,
        None => StatusCode::OK,
    };
    let mut body = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
    body["channel_id"] = json!(channel_id.get().to_string());
    Ok((status, Json(body)))
}

#[derive(Debug, Default, Deserialize)]
pub struct AutomationsQuery {
    requester: Option<String>,
    caller_channel_id: Option<String>,
    channel_id: Option<String>,
    agent_id: Option<String>,
    kind: Option<Kind>,
    #[serde(default)]
    include_ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Stop,
    Resume,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ScopeName {
    Item,
    Requester,
    All,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlBody {
    action: Action,
    scope: ScopeName,
    id: Option<String>,
    requester_user_id: Option<String>,
    caller_channel_id: Option<String>,
    reason: Option<String>,
}

fn failed(error: anyhow::Error) -> AppError {
    AppError::database(error.to_string())
}

struct Caller {
    viewer: Viewer,
    user: Option<String>,
    turn: Option<LiveInput>,
}

async fn caller(service: &Automations, channel: Option<&str>) -> AppResult<Caller> {
    let Some(channel) = channel else {
        return Ok(Caller {
            viewer: Viewer::Operator,
            user: None,
            turn: None,
        });
    };
    let channel = respond::channel_id(channel)
        .map_err(|_| AppError::bad_request("invalid caller_channel_id"))?;
    let turn = service.channel_turn(channel.get()).await.map_err(failed)?;
    let user = service.turn_user(turn.as_ref()).await.map_err(failed)?;
    let user = user.ok_or_else(|| {
        forbidden("요청한 Discord 사용자를 확인할 수 없습니다. Discord 글로 연 턴에서 다시 시도하거나 `agentdesk guide automation`을 참고하세요.")
            .with_context("reason", "automation_requester_unverified")
    })?;
    Ok(Caller {
        viewer: service.viewer(user.clone()).await,
        user: Some(user),
        turn,
    })
}

pub async fn list_automations(
    State(state): State<AppState>,
    Query(query): Query<AutomationsQuery>,
) -> AppResult<Json<Value>> {
    let service = Automations::new(&state)?;
    let caller = caller(&service, query.caller_channel_id.as_deref()).await?;
    let requester = match query.requester.as_deref() {
        Some("me") => Some(
            (caller.user.clone())
                .ok_or_else(|| AppError::bad_request("requester=me needs caller_channel_id"))?,
        ),
        requester => requester.map(str::to_string),
    };
    let filter = Filter {
        id: None,
        requester,
        channel_id: query.channel_id,
        agent_id: query.agent_id,
        kind: query.kind,
        include_ended: query.include_ended,
    };
    let listing = service
        .list(&caller.viewer, &filter)
        .await
        .map_err(failed)?;
    let mark = global_stop::current(state.require_pg_pool()?).await;
    Ok(Json(json!({
        "global_stop": mark.map_err(respond::database_unavailable)?,
        "complete": listing.complete(),
        "sources": listing.sources,
        "items": listing.items,
    })))
}

pub async fn node_inputs(State(state): State<AppState>) -> AppResult<Json<Vec<LiveInput>>> {
    let inputs = Automations::new(&state)?.local_inputs(None).await;
    inputs.map(Json).map_err(|error| {
        let status = StatusCode::SERVICE_UNAVAILABLE;
        AppError::new(status, ErrorCode::Discord, error.to_string())
    })
}

async fn control_all(state: &AppState, action: Action, reason: Option<&str>) -> AppResult<Reply> {
    let pool = state.require_pg_pool()?;
    let written = match action {
        Action::Stop => global_stop::stop(pool, respond::trimmed_nonempty(reason)).await,
        Action::Resume => global_stop::resume(pool).await,
    };
    written.map_err(respond::database_unavailable)?;
    let mark = global_stop::current(pool).await;
    let mark = mark.map_err(respond::database_unavailable)?;
    tracing::info!(?action, ?mark, "global stop mark written");
    Ok(respond::ok(
        json!({"ok": true, "action": action, "scope": "all", "global_stop": mark}),
    ))
}

pub async fn control_automations(
    State(state): State<AppState>,
    mut parts: Parts,
    body: Result<Json<ControlBody>, JsonRejection>,
) -> AppResult<Reply> {
    let invalid = |message: String| {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        AppError::new(status, ErrorCode::Validation, message)
    };
    let Json(body) = body.map_err(|error| invalid(error.body_text()))?;
    if matches!(body.scope, ScopeName::All) {
        if body.id.is_some() || body.requester_user_id.is_some() {
            return Err(invalid(
                "scope all takes neither id nor requester_user_id".into(),
            ));
        }
        if body.caller_channel_id.is_some() || !super::is_local_operator(&mut parts, &state).await {
            return Err(forbidden("global_stop_local_operator_only"));
        }
        return control_all(&state, body.action, body.reason.as_deref()).await;
    }
    let service = Automations::new(&state)?;
    let caller = caller(&service, body.caller_channel_id.as_deref()).await?;
    let asked = body.id.clone();
    let (name, scope) = match (body.scope, body.id, body.requester_user_id) {
        _ if body.action == Action::Resume || body.reason.is_some() => {
            return Err(invalid("resume and reason take scope all".into()));
        }
        (ScopeName::Item, Some(id), None) => ("item", Scope::Item(id)),
        (ScopeName::Requester, None, asked) => {
            let user = asked.or_else(|| caller.user.clone());
            let user = user.ok_or_else(|| {
                invalid("requester stop needs caller_channel_id or requester_user_id".into())
            })?;
            if matches!(&caller.viewer, Viewer::User(own) if *own != user) {
                return Err(forbidden("automation_requester_mismatch"));
            }
            ("requester", Scope::Requester(user))
        }
        _ => {
            return Err(invalid(
                "scope item takes id; scopes requester and all take none".into(),
            ));
        }
    };
    let dashboard =
        body.caller_channel_id.is_none() && parts.extensions.get::<DashboardAction>().is_some();
    let control = NodeInputs(&state, dashboard, asked);
    let results = service.stop(scope, &caller.viewer, caller.turn.as_ref(), &control);
    let results = Box::pin(results).await.map_err(failed)?;
    let results = results.ok_or_else(|| AppError::not_found("automation not found"))?;
    let mut summary = BTreeMap::<&str, usize>::new();
    for outcome in &results {
        *summary.entry(outcome.result).or_default() += 1;
    }
    let ok = !summary.contains_key("unconfirmed") && !summary.contains_key("failed");
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::MULTI_STATUS
    };
    let mut body = json!({
        "ok": ok, "action": "stop", "scope": name, "summary": summary, "results": results,
    });
    if !ok {
        body["retry"] = json!("same_request");
    }
    Ok((status, Json(body)))
}

struct NodeInputs<'a>(&'a AppState, bool, Option<String>);

impl NodeInputs<'_> {
    async fn post(&self, node: &str, input: &LiveInput, body: Value) -> Reply {
        let channel = input.channel_id.to_string();
        let turn = input.kind == LiveInputKind::Turn;
        let context = ForwardCallerContext::from(self.0);
        let Some(pool) = self.0.pg_pool_ref() else {
            return respond::pool_unavailable();
        };
        let target = match resolve_forward_target(&context, Some(node), pool).await {
            ForwardResolution::Local => {
                if !turn {
                    let registry = match super::channel_registry(self.0) {
                        Ok(registry) => registry,
                        Err(reply) => return reply,
                    };
                    let message = Some(MessageId::new(input.message_id));
                    let (channel, provider) = (ChannelId::new(input.channel_id), &input.provider);
                    return cancel_here(registry, channel, Some(provider), message)
                        .await
                        .unwrap_or_else(|reply| reply);
                }
                let (headers, service) = (HeaderMap::new(), self.0.queue_service());
                let registry = self.0.health_registry.as_ref();
                let command = (false, None);
                let cancel =
                    service.cancel_turn(registry, &channel, command, &headers, &context, None);
                let message = MessageId::new(input.message_id);
                return match FENCED_EXECUTION.scope(message, cancel).await {
                    Ok(answer) => respond::ok(answer),
                    Err(error) => error.into_json_response(),
                };
            }
            ForwardResolution::Forward(target) => target,
            ForwardResolution::Unavailable { status, body } => return (status, Json(body)),
        };
        let path = if turn {
            format!("/api/turns/{channel}/cancel")
        } else {
            format!("/api/channels/{channel}/queued-inputs/cancel")
        };
        match trusted_request(&context, &target, Method::POST, &path) {
            Ok(request) => {
                forward_json_response(request.json(&body), "automation stop", &target).await
            }
            Err(refused) => refused,
        }
    }
}

#[async_trait::async_trait]
impl InputStop for NodeInputs<'_> {
    async fn stop(&self, node: &str, input: &LiveInput) -> Result<Stopped, String> {
        let message = input.message_id.to_string();
        let (body, done) = match input.kind {
            LiveInputKind::Turn => (json!({"expected_message_id": message}), "stopped"),
            LiveInputKind::QueuedInput => (
                json!({"message_id": message, "provider": input.provider}),
                "cancelled_before_start",
            ),
        };
        let (status, Json(answer)) = Box::pin(self.post(node, input, body)).await;
        let refused = answer["turn_status"] == "refused" || answer["outcome"] == "not_waiting";
        if status.is_success() && !refused {
            use crate::services::agents::delegation;
            let asked = self
                .2
                .as_deref()
                .and_then(|id| id.strip_prefix("delegation:"));
            let first = delegation::delegations_of(&input.origins).next();
            if self.1
                && let Some(pool) = self.0.pg_pool_ref()
                && let Some(origin) = asked.or(first.map(String::as_str))
            {
                let until = delegation::user_stop::stop(pool, origin, "dashboard").await;
                return Ok((done, until.map_err(|error| error.to_string())?));
            }
            return Ok((done, None));
        }
        let reason = ["reason", "error", "intent", "outcome"];
        let reason = reason.iter().find_map(|key| answer[*key].as_str());
        Err(reason.unwrap_or("refused").to_string())
    }
}
