use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

mod hook_event;
pub use crate::services::agent_protocol::choice::stop_requests;
pub use hook_event::HookEvent;
pub use hook_event::HookFanout;
pub use hook_event::{
    CHOICE_REQUESTS, ChoiceRequest, KeptChoice, choice_answer, choice_request, keep_choice_request,
    note_choice_hook, restore_choice_request, restore_question, settle_choice_request,
};
pub use hook_event::{decide, permission, permission_channels, permission_end, permission_open};
pub mod adoption_retry;
pub mod observation_ingress;
#[cfg(all(test, unix))]
#[path = "hook_server/rehydration_ingress_tests.rs"]
mod rehydration_ingress_tests;
pub mod relay_receipts;
pub use adoption_retry::retry_deferred_claude_adoptions;
pub use observation_ingress::{
    EndFailedTurn, FailedStop, install_failed_stop, mark_boot_discovery_complete,
};
use relay_receipts::{RelayReceiptBegin, RelayReceiptLedger, RelayReceiptPin, RelayReceiptTicket};

const EVENT_BUFFER_CAPACITY: usize = 256;
const GUIDE_DELIVERY_RESERVE: chrono::Duration = chrono::Duration::milliseconds(50);

static HOOK_ENDPOINT: LazyLock<RwLock<Option<String>>> = LazyLock::new(|| RwLock::new(None));
static HOOK_SERVER_STATE: LazyLock<HookServerState> = LazyLock::new(HookServerState::new);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEventKind {
    SessionStart,
    UserPromptSubmit,
    Stop,
    StopFailure,
    PreToolUse,
    PermissionRequest,
    PermissionDenied,
    PostToolUse,
    PostToolUseFailure,
    PreCompact,
    PostCompact,
    Notification,
    SubagentStop,
    SessionState,
    Unknown(String),
}

impl HookEventKind {
    pub fn from_path(value: &str) -> Self {
        use serde::de::value::{Error, StrDeserializer};
        let name = normalize_hook_event_name(value);
        Self::deserialize(StrDeserializer::<Error>::new(&name)).unwrap_or(Self::Unknown(name))
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::SessionStart => "session_start",
            Self::UserPromptSubmit => "user_prompt_submit",
            Self::Stop => "stop",
            Self::StopFailure => "stop_failure",
            Self::PreToolUse => "pre_tool_use",
            Self::PermissionRequest => "permission_request",
            Self::PermissionDenied => "permission_denied",
            Self::PostToolUse => "post_tool_use",
            Self::PostToolUseFailure => "post_tool_use_failure",
            Self::PreCompact => "pre_compact",
            Self::PostCompact => "post_compact",
            Self::Notification => "notification",
            Self::SubagentStop => "subagent_stop",
            Self::SessionState => "session_state",
            Self::Unknown(value) => value.as_str(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct HookBroadcastProbe {
    pub primary_discarded: std::sync::atomic::AtomicBool,
    pub primary_sent: tokio::sync::Notify,
    pub release_alias: tokio::sync::Notify,
}

#[derive(Clone)]
pub struct HookServerState {
    event_tx: broadcast::Sender<HookEvent>,
    relay_receipts: RelayReceiptLedger,
    claude_projects_root: Option<PathBuf>,
    #[cfg(any(test, feature = "test-support"))]
    pub broadcast_probe: Option<std::sync::Arc<HookBroadcastProbe>>,
}

impl HookServerState {
    pub fn new() -> Self {
        let (event_tx, _) = broadcast::channel(EVENT_BUFFER_CAPACITY);
        Self {
            event_tx,
            relay_receipts: RelayReceiptLedger::default(),
            #[cfg(any(test, feature = "test-support"))]
            broadcast_probe: None,
            claude_projects_root:
                crate::services::claude_tui::hook_output_guard::configured_claude_projects_root(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn new_with_claude_projects_root(claude_projects_root: PathBuf) -> Self {
        let mut state = Self::new();
        state.claude_projects_root = Some(claude_projects_root);
        state
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HookEvent> {
        self.event_tx.subscribe()
    }
}

impl Default for HookServerState {
    fn default() -> Self {
        Self::new()
    }
}

pub struct HookEndpointGuard {
    endpoint: String,
    _relay_recovery_owner:
        Option<crate::services::claude_tui::hook_relay::OrderedHookRelayRecoveryOwner>,
}

impl Drop for HookEndpointGuard {
    fn drop(&mut self) {
        clear_hook_endpoint_if_current(&self.endpoint);
    }
}

pub fn publish_hook_endpoint(endpoint: String) -> HookEndpointGuard {
    *HOOK_ENDPOINT
        .write()
        .unwrap_or_else(|error| error.into_inner()) = Some(endpoint.clone());
    HookEndpointGuard {
        endpoint,
        _relay_recovery_owner: crate::services::claude_tui::hook_relay::start_relay_recovery_owner(
        ),
    }
}

fn clear_hook_endpoint_if_current(expected: &str) {
    let mut endpoint = HOOK_ENDPOINT
        .write()
        .unwrap_or_else(|error| error.into_inner());
    if endpoint.as_deref() == Some(expected) {
        *endpoint = None;
    }
}

pub fn current_hook_endpoint() -> Option<String> {
    HOOK_ENDPOINT
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

pub fn subscribe_hook_events() -> broadcast::Receiver<HookEvent> {
    HOOK_SERVER_STATE.subscribe()
}

pub type SessionGuide = Arc<
    dyn Fn(u64, &HookEvent, DateTime<Utc>) -> futures::future::BoxFuture<'_, Option<String>>
        + Send
        + Sync,
>;

pub fn hook_receiver_router(guide: SessionGuide) -> Router {
    observation_ingress::note_receiver_start();
    hook_receiver_router_with_state(HOOK_SERVER_STATE.clone()).layer(axum::Extension(guide))
}

pub fn hook_receiver_router_with_state(state: HookServerState) -> Router {
    super::readiness::initialize();
    Router::new()
        .route("/hooks/{provider}/{event}", post(receive_hook))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(state)
}

fn activity_published_at(headers: &HeaderMap) -> Option<DateTime<Utc>> {
    let value = headers.get(relay_receipts::RELAY_PUBLISHED_AT_HEADER)?;
    value.to_str().ok()?.parse().ok()
}

pub(super) fn note_claude_activity(
    headers: &HeaderMap,
    kind: &HookEventKind,
    payload: &Value,
    continuing: bool,
) {
    let Some((ctx, at)) = hook_event::original_context(headers)
        .zip(activity_published_at(headers))
        .filter(|(ctx, at)| {
            *at <= Utc::now()
                && *at >= ctx.created_at
                && observation_ingress::current_context("claude", ctx)
        })
    else {
        return;
    };
    if headers.get("x-agentdesk-permission").is_none() {
        note_choice_hook(&ctx.execution_nonce, kind, payload, at);
    }
    let (Some(native), Some(path), Some(channel)) = (
        payload["session_id"].as_str(),
        payload["transcript_path"]
            .as_str()
            .map(std::path::Path::new),
        ctx.channel_id,
    ) else {
        return;
    };
    if let Some(remember) = super::activity::observe_hook(
        &ctx.tmux_session,
        (&ctx.execution_nonce, channel, native, path),
        kind,
        payload,
        at,
        matches!(
            kind,
            HookEventKind::UserPromptSubmit | HookEventKind::Stop | HookEventKind::StopFailure
        ) && at >= *super::readiness::STARTED,
        continuing,
    ) && observation_ingress::before_pin(&ctx, channel, native, path)
    {
        remember();
    }
}

#[derive(Debug, Deserialize)]
struct HookQuery {
    session_id: Option<String>,
}

fn hook_routing_session_ids(
    command_session_id: Option<String>,
    payload_session_id: Option<String>,
    command_is_registered: bool,
    payload_is_registered: bool,
) -> (Option<String>, Option<String>) {
    match (command_session_id, payload_session_id) {
        (Some(command), Some(payload))
            if command != payload && !command_is_registered && payload_is_registered =>
        {
            (Some(payload), None)
        }
        (Some(command), Some(payload))
            if command != payload && command_is_registered && payload_is_registered =>
        {
            (Some(command), Some(payload))
        }
        (Some(command), _) => (Some(command), None),
        (None, payload) => (payload, None),
    }
}

async fn receive_hook(
    State(state): State<HookServerState>,
    Path((provider, event)): Path<(String, String)>,
    Query(query): Query<HookQuery>,
    headers: HeaderMap,
    guide: Option<axum::Extension<SessionGuide>>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let raw_provider = provider.clone();
    let raw_event = event.clone();
    let provider = provider.trim().to_ascii_lowercase();
    if provider.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "missing provider" })),
        );
    }

    let receipt_pin = RelayReceiptPin::new(
        &raw_provider,
        &raw_event,
        query.session_id.as_deref(),
        &payload,
        &headers,
    );
    let receipt_ticket = match state
        .relay_receipts
        .begin(&headers, receipt_pin, Utc::now())
    {
        RelayReceiptBegin::Legacy => None,
        RelayReceiptBegin::Fresh(ticket) => Some(ticket),
        RelayReceiptBegin::Respond(response) => {
            return (response.status, Json(response.body));
        }
    };

    if provider == "claude" && HookEventKind::from_path(&event) == HookEventKind::SessionState {
        super::readiness::note_session_state(
            hook_event::original_context(&headers).as_ref(),
            activity_published_at(&headers),
            &payload,
        );
        let body = json!({ "ok": true, "provider": provider, "event": event });
        return finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true);
    }

    let hook_kind = HookEventKind::from_path(&event);
    let unusable_failure = hook_kind == HookEventKind::StopFailure
        && (provider != "claude"
            || payload["prompt_id"]
                .as_str()
                .is_none_or(|id| id.trim().is_empty())
            || payload["agent_id"].is_string()
            || payload["agent_transcript_path"].is_string());
    let context = hook_event::original_context(&headers);
    if unusable_failure || context.as_ref().is_some_and(adoption_retry::released) {
        let body = json!({ "ok": true, "provider": provider, "event": event, "detached": true });
        return finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true);
    }
    let command_session_id = query.session_id.as_deref().and_then(non_empty_string);
    let observed_payload_session_id = payload_session_id(&payload);
    let ingress = observation_ingress::observe_binding_hook(
        &provider,
        &event,
        command_session_id.as_deref(),
        observed_payload_session_id.as_deref(),
        &payload,
        &headers,
    );
    if let Some(refused) = observation_ingress::refusal(
        &state.relay_receipts,
        receipt_ticket.clone(),
        ingress,
        &provider,
        &event,
    ) {
        return refused;
    }
    let activity_accepted = matches!(
        ingress,
        observation_ingress::IngressOutcome::Proceed(_)
            | observation_ingress::IngressOutcome::Durable(_)
    );
    if hook_kind == HookEventKind::StopFailure {
        let (outcome, recorded) = if activity_accepted && provider == "claude" {
            observation_ingress::record_failed_stop(&headers, &payload, ingress).await
        } else {
            (ingress, false)
        };
        if let Some(refused) = observation_ingress::refusal(
            &state.relay_receipts,
            receipt_ticket.clone(),
            outcome,
            &provider,
            &event,
        ) {
            return refused;
        }
        if !recorded {
            let body =
                json!({ "ok": true, "provider": provider, "event": event, "detached": true });
            return finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true);
        }
    }
    let reply_deadline = relay_receipts::reply_deadline(&headers);
    if !matches!(
        hook_kind,
        HookEventKind::SessionStart | HookEventKind::UserPromptSubmit
    ) && reply_deadline.is_some_and(|deadline| deadline <= Utc::now())
    {
        tracing::info!(provider, event, ?ingress, "late hook observed detached");
        let body = json!({ "ok": true, "provider": provider, "event": event, "detached": true,
            "binding_observation": format!("{ingress:?}") });
        return finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true);
    }
    let registered = |id: &str| {
        crate::services::tui_prompt_dedupe::provider_session_is_registered(&provider, id)
    };
    let command_is_registered = command_session_id.as_deref().is_some_and(registered);
    let payload_is_registered = observed_payload_session_id
        .as_deref()
        .is_some_and(registered);
    let (session_id, alias_session_id) = hook_routing_session_ids(
        command_session_id,
        observed_payload_session_id.clone(),
        command_is_registered,
        payload_is_registered,
    );
    let Some(session_id) = session_id else {
        return finish_hook_receipt(
            &state,
            receipt_ticket,
            StatusCode::BAD_REQUEST,
            json!({ "ok": false, "error": "missing session_id" }),
            false,
        );
    };

    if provider == "claude"
        && matches!(hook_kind, HookEventKind::Stop | HookEventKind::SubagentStop)
        && !crate::services::claude_tui::memento_feedback::stop_hook_active(&payload)
    {
        match observation_ingress::inspect_claude_output(
            &payload,
            state.claude_projects_root.as_deref(),
            context.as_ref(),
            &session_id,
            observed_payload_session_id
                .as_deref()
                .unwrap_or(&session_id),
        ) {
            Ok(inspection) => match inspection.verdict {
                crate::services::provider_output_guard::ProviderOutputVerdict::Clean => {}
                crate::services::provider_output_guard::ProviderOutputVerdict::Hold { kind }
                | crate::services::provider_output_guard::ProviderOutputVerdict::Blocked { kind } =>
                {
                    tracing::warn!(
                        provider,
                        hook_event = event,
                        verdict_kind = kind.as_str(),
                        session_id,
                        output_bytes = inspection.byte_len,
                        output_chars = inspection.char_len,
                        "blocked Claude completion containing harness control data"
                    );
                    super::readiness::note_hook(
                        &provider,
                        &hook_kind,
                        &session_id,
                        &payload,
                        context.as_ref(),
                        activity_published_at(&headers),
                        true,
                    );
                    if activity_accepted {
                        note_claude_activity(&headers, &hook_kind, &payload, true);
                    }
                    return finish_hook_receipt(
                        &state,
                        receipt_ticket,
                        StatusCode::ACCEPTED,
                        json!({
                            "decision": "block",
                            "reason": crate::services::claude_tui::hook_output_guard::CLAUDE_HOOK_BLOCK_REASON,
                        }),
                        true,
                    );
                }
            },
            Err(error) => tracing::warn!(
                provider,
                event = hook_kind.as_str(),
                session_id,
                reason = error.as_str(),
                "Claude completion transcript guard unavailable; failing open at hook boundary"
            ),
        }
    }
    let payload_is_noise = is_informational_empty_payload(&payload);
    let event = HookEvent {
        provider: provider.clone(),
        session_id: session_id.clone(),
        kind: hook_kind,
        received_at: Utc::now(),
        original_context: context,
        payload,
        fanout: None,
    };
    let alias_event = alias_session_id.map(|alias_session_id| HookEvent {
        session_id: alias_session_id,
        fanout: Some(HookFanout {
            origin_session_id: event.session_id.clone(),
            primary_discarded: false,
        }),
        ..event.clone()
    });
    let event_name = event.kind.as_str().to_string();
    if matches!(event.kind, HookEventKind::Unknown(_)) {
        tracing::warn!(
            provider,
            event = event_name,
            session_id,
            "unknown tui hook event accepted for provider-scoped telemetry"
        );
    }
    let relay_published = activity_published_at(&headers);
    super::readiness::note_hook(
        &event.provider,
        &event.kind,
        &event.session_id,
        &event.payload,
        event.original_context.as_ref(),
        relay_published,
        false,
    );
    if activity_accepted && event.provider == "claude" {
        note_claude_activity(&headers, &event.kind, &event.payload, false);
    }
    crate::services::codex_tui::readiness::note_hook(
        activity_accepted,
        &event.provider,
        &event.kind,
        &event.payload,
        event.original_context.as_ref(),
        relay_published,
    );
    observation_ingress::wake_writer(activity_accepted, &event);
    let mut body = json!({
        "ok": true,
        "provider": provider,
        "event": event_name,
        "session_id": session_id,
        "binding_observation": format!("{ingress:?}")
    });
    if activity_accepted
        && super::hook_bundle::guide_event(&provider, &raw_event, &event.payload)
        && let Some(axum::Extension(refresh)) = guide
        && let Some(ctx) = &event.original_context
        && let Some(channel) = ctx.channel_id.filter(|id| *id != 0)
        && (event.kind == HookEventKind::SessionStart
            || ctx.created_at.timestamp_millis()
                < crate::services::process_boot::initialize().started_at_ms)
        && observation_ingress::current_context(&provider, ctx)
        && let Some(deadline) = reply_deadline
        && let Some(commit_by) = deadline.checked_sub_signed(GUIDE_DELIVERY_RESERVE)
        && commit_by > Utc::now()
        && let Ok(remaining) = (deadline - Utc::now()).to_std()
        && let Ok(Some(text)) =
            tokio::time::timeout(remaining, refresh(channel, &event, commit_by)).await
    {
        body["additionalContext"] = text.into();
    }
    let approval = event.original_context.as_ref().and_then(|ctx| {
        let published = relay_published?;
        let channel = ctx.channel_id.filter(|id| *id != 0)?;
        (activity_accepted
            && matches!(provider.as_str(), "claude" | "codex")
            && event.kind == HookEventKind::PermissionRequest
            && headers
                .get("x-agentdesk-permission")
                .is_some_and(|h| h == "live")
            && published >= ctx.created_at
            && published <= Utc::now() + chrono::Duration::seconds(1)
            && receipt_ticket.is_some())
        .then(|| (ctx.clone(), channel, event.payload.clone(), published))
    });
    let should_drop_broadcast = payload_is_noise
        && !matches!(
            event.kind,
            HookEventKind::Stop | HookEventKind::StopFailure | HookEventKind::SubagentStop
        );
    if should_drop_broadcast {
        tracing::debug!(
            provider,
            event = event_name,
            session_id,
            "tui hook event has empty payload; dropping broadcast"
        );
    } else {
        let primary_discarded = state.event_tx.send(event).is_err();
        #[cfg(any(test, feature = "test-support"))]
        if let Some(probe) = state.broadcast_probe.as_ref() {
            probe
                .primary_discarded
                .store(primary_discarded, std::sync::atomic::Ordering::SeqCst);
            probe.primary_sent.notify_one();
            probe.release_alias.notified().await;
        }
        let alias_discarded = alias_event
            .map(|mut alias_event| {
                if let Some(fanout) = alias_event.fanout.as_mut() {
                    fanout.primary_discarded = primary_discarded;
                }
                state.event_tx.send(alias_event).is_err()
            })
            .unwrap_or(true);
        if primary_discarded && alias_discarded {
            tracing::debug!(
                provider,
                event = event_name,
                session_id,
                "tui hook event accepted with no subscribers; event discarded"
            );
        }
    }

    let receipt = finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true);
    if let Some((ctx, channel, payload, published)) = approval {
        let nonce = &ctx.execution_nonce;
        let current = || {
            !crate::services::session_host::execution_detached(nonce)
                && !crate::services::session_host::execution_closing(nonce)
                && observation_ingress::current_context(&provider, &ctx)
        };
        let session = query.session_id.as_deref().unwrap_or_default();
        if current()
            && let Some(live) =
                hook_event::Permission::receive(&headers, published, &ctx, session, &payload)
        {
            return match hook_event::ask(&ctx, channel, payload, live, current).await {
                Some(body) => (StatusCode::ACCEPTED, Json(body)),
                None => (StatusCode::TOO_EARLY, Json(json!({}))),
            };
        }
        return (StatusCode::ACCEPTED, Json(json!({})));
    }
    receipt
}

fn finish_hook_receipt(
    state: &HookServerState,
    ticket: Option<RelayReceiptTicket>,
    status: StatusCode,
    body: Value,
    accepted: bool,
) -> (StatusCode, Json<Value>) {
    if let Some(ticket) = ticket {
        if accepted {
            state
                .relay_receipts
                .finish_accepted(ticket, status, body.clone());
        } else {
            state
                .relay_receipts
                .finish_failed(ticket, status, body.clone());
        }
    }
    (status, Json(body))
}

pub(crate) fn is_informational_empty_payload(payload: &Value) -> bool {
    match payload {
        Value::Null => true,
        Value::Object(map) if map.is_empty() => true,
        Value::Array(_) => payload.as_array().is_some_and(Vec::is_empty),
        Value::Object(map) => map.iter().all(|(key, value)| is_noise_field(key, value)),
        _ => false,
    }
}

fn is_noise_field(key: &str, value: &Value) -> bool {
    if matches!(
        key,
        "session_id"
            | "sessionId"
            | "provider"
            | "event"
            | "event_name"
            | "kind"
            | "type"
            | "received_at"
    ) {
        return true;
    }
    match value {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn payload_session_id(payload: &Value) -> Option<String> {
    crate::services::tui_input::first_nonempty_str(payload, &["session_id", "sessionId"])
}

fn non_empty_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_hook_event_name(value: &str) -> String {
    let mut name = String::new();
    for ch in value.trim().chars() {
        if ch.is_ascii_uppercase() && !name.is_empty() {
            name.push('_');
        }
        name.push(match ch {
            '-' | ' ' => '_',
            _ => ch.to_ascii_lowercase(),
        });
    }
    name
}

#[cfg(any(test, feature = "test-support"))]
pub static ENDPOINT_TEST_LOCK: LazyLock<std::sync::Mutex<()>> =
    LazyLock::new(|| std::sync::Mutex::new(()));

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn choice_requests_keep_subagents_across_root_stop_and_prompt_changes() {
        let nonce = uuid::Uuid::new_v4().to_string();
        let question = json!({"questions":[{"question":"Proceed?","options":[{"label":"Yes"},{"label":"No"}]}]});
        let root = json!({"prompt_id":"root-1","tool_name":"AskUserQuestion","tool_use_id":"root","tool_input":question});
        let child = json!({"agent_id":"child-a","agent_type":"Explore","tool_name":"AskUserQuestion","tool_use_id":"child","tool_input":question});
        let hook = |kind, payload: &Value| note_choice_hook(&nonce, &kind, payload, Utc::now());
        let matching = |request: &ChoiceRequest| matches!(request, ChoiceRequest::Question { title, .. } if title == "Proceed?");
        for payload in [&root, &child] {
            hook(HookEventKind::PreToolUse, payload);
            let mut ask = payload.clone();
            ask["tool_use_id"] = Value::Null;
            ask.as_object_mut().unwrap().remove("agent_type");
            hook(HookEventKind::PermissionRequest, &ask);
        }
        assert!(choice_request(&nonce, matching).is_none());
        hook(HookEventKind::Stop, &json!({}));
        let (seq, id, _, agent) = choice_request(&nonce, matching).unwrap();
        assert_eq!((id.as_str(), agent.as_deref()), ("child", Some("Explore")));

        let mut next_root = root.clone();
        next_root["prompt_id"] = json!("root-2");
        next_root["tool_input"]["questions"][0]["question"] = json!("Other?");
        hook(HookEventKind::PreToolUse, &next_root);
        assert_eq!(choice_request(&nonce, matching).unwrap().0, seq);
        let mut sibling = child.clone();
        sibling["agent_id"] = json!("child-b");
        sibling["tool_input"]["questions"][0]["question"] = json!("Other?");
        hook(HookEventKind::PreToolUse, &sibling);
        assert!(choice_request(&nonce, matching).is_none());
        hook(HookEventKind::SubagentStop, &json!({"agent_id":"child-b"}));
        assert_eq!(choice_request(&nonce, matching).unwrap().0, seq);

        hook(HookEventKind::PostToolUseFailure, &sibling);
        assert_eq!(choice_request(&nonce, matching).unwrap().0, seq);
        let mut end = child.clone();
        end.as_object_mut().unwrap().remove("agent_type");
        hook(HookEventKind::PostToolUseFailure, &end);
        assert!(choice_request(&nonce, matching).is_none());
        assert_eq!(choice_answer(&nonce, seq, "child"), Some(Value::Null));
        assert_eq!(choice_answer(&nonce, seq, "different"), None);
        hook(HookEventKind::Stop, &json!({}));
        assert_eq!(choice_answer(&nonce, seq, "child"), Some(Value::Null));
        hook(HookEventKind::SubagentStop, &json!({"agent_id":"child-a"}));
        assert_eq!(choice_answer(&nonce, seq, "child"), None);
        let mut unnamed = child.clone();
        unnamed["agent_type"] = json!("");
        hook(HookEventKind::PreToolUse, &unnamed);
        hook(HookEventKind::PermissionRequest, &unnamed);
        assert_eq!(
            choice_request(&nonce, matching).unwrap().3.as_deref(),
            Some("")
        );
        hook(HookEventKind::SubagentStop, &json!({"agent_id":"child-a"}));
        assert!(choice_request(&nonce, matching).is_none());

        for at in 0..65 {
            let mut root_call = root.clone();
            root_call["tool_use_id"] = json!(format!("root-{at}"));
            hook(HookEventKind::PreToolUse, &root_call);
        }
        hook(HookEventKind::PreToolUse, &child);
        hook(HookEventKind::PermissionRequest, &child);
        assert!(choice_request(&nonce, matching).is_none());
        hook(HookEventKind::Stop, &json!({}));
        assert_eq!(choice_request(&nonce, matching).unwrap().1, "child");
        hook(HookEventKind::SubagentStop, &json!({"agent_id":"child-a"}));
        assert!(choice_request(&nonce, matching).is_none());
    }

    #[tokio::test]
    async fn permission_end_reports_expired_immediately_after_decide_and_drop() {
        use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
        use crate::test_support::wait::{WAIT_CAP, await_within};

        let nonce = uuid::Uuid::new_v4().to_string();
        let channel = 91_032_521u64;
        let ctx = BindingContext {
            schema: 1,
            provider: "claude".into(),
            created_at: Utc::now(),
            execution_nonce: nonce.clone(),
            tmux_session: "adk-claude-test".into(),
            channel_id: Some(channel),
            owner_runtime_root: "/tmp".into(),
            host: None,
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: None,
            first_prompt_digest: None,
            source_policy: None,
            resume_start: None,
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            relay_receipts::RELAY_REQUEST_ID_HEADER,
            uuid::Uuid::new_v4().to_string().parse().unwrap(),
        );
        let wait_permission = async || {
            await_within(
                async {
                    loop {
                        if let Some(found) = permission("claude", channel, None) {
                            break found;
                        }
                        tokio::task::yield_now().await;
                    }
                },
                WAIT_CAP,
            )
            .await
        };

        let call = json!({
            "prompt_id": "turn",
            "tool_name": "Bash",
            "tool_input": { "command": "mkdir fifth" }
        });
        let answered_live =
            hook_event::Permission::receive(&headers, Utc::now(), &ctx, "parent", &call).unwrap();
        let answered_ctx = ctx.clone();
        let answered_call = call.clone();
        let answered_task = tokio::spawn(async move {
            hook_event::ask(&answered_ctx, channel, answered_call, answered_live, || {
                true
            })
            .await
        });
        let (_, (answered_seq, answered_id, _)) = wait_permission().await;
        let mut answered_written =
            decide(&nonce, answered_seq, &answered_id, json!("allow")).unwrap();
        assert_eq!(
            await_within(answered_written.recv(), WAIT_CAP).await,
            Some(true)
        );
        assert!(
            await_within(answered_task, WAIT_CAP)
                .await
                .unwrap()
                .is_some()
        );

        let live =
            hook_event::Permission::receive(&headers, Utc::now(), &ctx, "parent", &call).unwrap();
        let ask_ctx = ctx.clone();
        let ask_call = call.clone();
        let ask_task = tokio::spawn(async move {
            hook_event::ask(&ask_ctx, channel, ask_call, live, || true).await
        });
        let (seen_nonce, (seq, request_id, _)) = wait_permission().await;
        assert_eq!(seen_nonce, nonce);
        let mut written = decide(&nonce, seq, &request_id, json!("allow")).unwrap();
        note_choice_hook(&nonce, &HookEventKind::PermissionDenied, &call, Utc::now());
        assert_eq!(permission_end(&request_id), Some("expired"));
        assert_eq!(permission_end(&answered_id), None);
        assert_eq!(await_within(written.recv(), WAIT_CAP).await, None);
        assert_eq!(
            await_within(ask_task, WAIT_CAP).await.unwrap(),
            Some(json!({}))
        );

        let dropped_call = json!({
            "prompt_id": "turn",
            "tool_name": "Bash",
            "tool_input": { "command": "mkdir sixth" }
        });
        let dropped_live =
            hook_event::Permission::receive(&headers, Utc::now(), &ctx, "parent", &dropped_call)
                .unwrap();
        let drop_ctx = ctx.clone();
        let drop_payload = dropped_call.clone();
        let drop_task = tokio::spawn(async move {
            hook_event::ask(&drop_ctx, channel, drop_payload, dropped_live, || true).await
        });
        let (_, (_, dropped_id, _)) = wait_permission().await;
        drop_task.abort();
        let _ = drop_task.await;
        note_choice_hook(
            &nonce,
            &HookEventKind::PermissionDenied,
            &dropped_call,
            Utc::now(),
        );
        assert_eq!(permission_end(&dropped_id), Some("expired"));
    }
}
