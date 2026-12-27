use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, Method, StatusCode, request::Parts},
};
use poise::serenity_prelude::{ChannelId, MessageId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AppState;
use super::respond::{self, Reply, error as refusal, present};
use crate::db::global_stop;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::services::automation::list::{
    Automations, Filter, Kind, LiveInput, LiveInputKind, LiveInputs, Viewer, forbidden,
};
use crate::services::automation::stop::{InputStop, Scope};
use crate::services::discord::health::{HealthRegistry, waiting_inputs::WaitingInputsError};
use crate::services::routines::RoutineStore;
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, forward_json_response, resolve_forward_target,
    trusted_request,
};
use crate::services::turn_orchestrator::{FENCED_EXECUTION, QueuedCancelTarget};

impl Automations {
    pub(crate) fn new<R: LiveInputs + 'static>(
        state: &crate::app_state::AppState<R>,
    ) -> AppResult<Self> {
        let registry = state.health_registry.clone();
        Ok(Self {
            store: RoutineStore::new_with_timezone_and_checkpoint_limit(
                Arc::new(state.require_pg_pool()?.clone()),
                state.config.routines.default_timezone.clone(),
                state.config.routines.max_checkpoint_bytes,
            ),
            registry: registry.map(|registry| registry as Arc<dyn LiveInputs>),
            nodes: ForwardCallerContext::from(state),
            thread_parent: |id| {
                crate::services::channel_roles::config_projection::known_thread_parent(
                    ChannelId::new(id),
                )
            },
        })
    }
}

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

fn channel_registry<'a>(
    state: &'a AppState,
    raw: &str,
) -> Result<(ChannelId, &'a Arc<HealthRegistry>), Reply> {
    let id = respond::channel_id(raw)?;
    let registry = state.health_registry.as_ref().ok_or_else(|| {
        refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "health registry unavailable in this runtime",
        )
    })?;
    Ok((id, registry))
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

pub async fn list_queued_inputs(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    Query(query): Query<WaitingInputsQuery>,
) -> Reply {
    let (channel_id, registry) = match channel_registry(&state, &channel_id) {
        Ok(pair) => pair,
        Err(reply) => return reply,
    };
    let provider = query.provider.as_deref();
    match registry.waiting_inputs(channel_id, provider).await {
        Ok((provider, inputs)) => (
            StatusCode::OK,
            Json(json!({
                "channel_id": channel_id.get().to_string(),
                "provider": provider,
                "count": inputs.len(),
                "inputs": inputs,
            })),
        ),
        Err(error) => runtime_error(error),
    }
}

pub async fn cancel_queued_inputs(
    State(state): State<AppState>,
    Path(channel_id): Path<String>,
    body: Bytes,
) -> Reply {
    let body: CancelWaitingInputsBody = if body.iter().all(u8::is_ascii_whitespace) {
        CancelWaitingInputsBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(body) => body,
            Err(error) => {
                return refusal(StatusCode::BAD_REQUEST, format!("invalid body: {error}"));
            }
        }
    };
    let (channel_id, registry) = match channel_registry(&state, &channel_id) {
        Ok(pair) => pair,
        Err(reply) => return reply,
    };
    let target = match body.message_id {
        None => None,
        Some(raw) => {
            let id = match &raw {
                Value::String(text) => text.trim().parse::<u64>().ok(),
                other => other.as_u64(),
            };
            match id.filter(|id| *id != 0) {
                Some(id) => Some(QueuedCancelTarget::SingleSelection(MessageId::new(id))),
                None => return refusal(StatusCode::BAD_REQUEST, "invalid message_id"),
            }
        }
    };
    let provider = body.provider.as_deref();
    let mut owner_lookup_failed = false;
    if let (Some(pool), Some(local)) = (&state.pg_pool, state.cluster_instance_id.as_deref()) {
        let channel = channel_id.get().to_string();
        let owner =
            crate::services::session_forwarding::load_cancel_turn_session(pool, &channel).await;
        match owner {
            Ok(session) => {
                let owner = session.and_then(|session| {
                    let matches_provider = provider.is_none_or(|requested| {
                        session
                            .provider_name
                            .as_deref()
                            .is_none_or(|active| active.eq_ignore_ascii_case(requested))
                    });
                    session.owner_instance_id.filter(|_| matches_provider)
                });
                if let Some(owner) = owner
                    .as_deref()
                    .map(str::trim)
                    .filter(|owner| !owner.is_empty() && *owner != local.trim())
                {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "cancel waiting inputs on the node owning the channel's active turn",
                            "owner_instance_id": owner,
                        })),
                    );
                }
            }
            Err(error) => {
                tracing::warn!(%channel_id, %error, "queued-input cancel owner lookup failed");
                owner_lookup_failed = true;
            }
        }
    }
    match registry
        .cancel_waiting_inputs(channel_id, provider, target)
        .await
    {
        Ok(report) => {
            if owner_lookup_failed && report.outcome == "not_waiting" {
                return refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "channel owner lookup unavailable",
                );
            }
            let status = match report.error {
                Some(_) => StatusCode::INTERNAL_SERVER_ERROR,
                None => StatusCode::OK,
            };
            let mut body = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
            body["channel_id"] = json!(channel_id.get().to_string());
            (status, Json(body))
        }
        Err(error) => runtime_error(error),
    }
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
    let control = NodeInputs(&state);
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

struct NodeInputs<'a>(&'a AppState);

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
                    let (state, bytes) = (self.0.clone(), Bytes::from(body.to_string()));
                    return cancel_queued_inputs(State(state), Path(channel), bytes).await;
                }
                let (headers, service) = (HeaderMap::new(), self.0.queue_service());
                let registry = self.0.health_registry.as_ref();
                let cancel =
                    service.cancel_turn(registry, &channel, false, &headers, &context, None);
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
    async fn stop(&self, node: &str, input: &LiveInput) -> Result<&'static str, String> {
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
            return Ok(done);
        }
        let reason = ["reason", "error", "intent", "outcome"];
        let reason = reason.iter().find_map(|key| answer[*key].as_str());
        Err(reason.unwrap_or("refused").to_string())
    }
}
