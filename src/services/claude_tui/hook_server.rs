use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};

use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, broadcast};

mod hook_event;
pub use hook_event::HookEvent;
pub use hook_event::HookFanout;
pub mod adoption_retry;
pub mod observation_ingress;
#[cfg(all(test, unix))]
#[path = "hook_server/rehydration_ingress_tests.rs"]
mod rehydration_ingress_tests;
pub mod relay_receipts;
pub use adoption_retry::retry_deferred_claude_adoptions;
pub use observation_ingress::{
    EndFailedTurn, FailedStop, boot_discovery_done, install_failed_stop,
    mark_boot_discovery_complete, note_claude_pane_registration,
};
use relay_receipts::{RelayReceiptBegin, RelayReceiptLedger, RelayReceiptPin, RelayReceiptTicket};

const EVENT_BUFFER_CAPACITY: usize = 256;

static HOOK_ENDPOINT: LazyLock<RwLock<Option<String>>> = LazyLock::new(|| RwLock::new(None));
static HOOK_SERVER_STATE: LazyLock<HookServerState> = LazyLock::new(HookServerState::new);
static PROMPT_READY_NOTIFY: LazyLock<Arc<Notify>> = LazyLock::new(|| Arc::new(Notify::new()));

/// Returns the global notify handle that is woken whenever a provider hook
/// event suggesting "prompt ready" arrives (currently `Stop` / `SubagentStop`).
///
/// Callers that need to await prompt readiness should register a waiter via
/// `notify.notified()` BEFORE issuing the prompt — `notify_waiters` only
/// wakes currently-registered waiters, so signals fired before subscription
/// are intentionally dropped to keep the channel edge-triggered.
pub fn prompt_ready_notify() -> Arc<Notify> {
    PROMPT_READY_NOTIFY.clone()
}

fn should_signal_prompt_ready(provider: &str, kind: &HookEventKind) -> bool {
    matches!(
        (provider, kind),
        (
            "claude" | "codex",
            HookEventKind::Stop | HookEventKind::StopFailure | HookEventKind::SubagentStop
        )
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEventKind {
    SessionStart,
    UserPromptSubmit,
    Stop,
    StopFailure,
    PreToolUse,
    PermissionRequest,
    PostToolUse,
    PreCompact,
    PostCompact,
    Notification,
    SubagentStop,
    SessionState,
    Unknown(String),
}

impl HookEventKind {
    pub fn from_path(value: &str) -> Self {
        match normalize_hook_event_name(value).as_str() {
            "session_start" => Self::SessionStart,
            "user_prompt_submit" => Self::UserPromptSubmit,
            "stop" => Self::Stop,
            "stop_failure" => Self::StopFailure,
            "pre_tool_use" => Self::PreToolUse,
            "permission_request" => Self::PermissionRequest,
            "post_tool_use" => Self::PostToolUse,
            "pre_compact" => Self::PreCompact,
            "post_compact" => Self::PostCompact,
            "notification" => Self::Notification,
            "subagent_stop" => Self::SubagentStop,
            "session_state" => Self::SessionState,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::SessionStart => "session_start",
            Self::UserPromptSubmit => "user_prompt_submit",
            Self::Stop => "stop",
            Self::StopFailure => "stop_failure",
            Self::PreToolUse => "pre_tool_use",
            Self::PermissionRequest => "permission_request",
            Self::PostToolUse => "post_tool_use",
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
    #[cfg(any(test, feature = "test-support"))]
    pub primary_discarded: std::sync::atomic::AtomicBool,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) primary_discarded: std::sync::atomic::AtomicBool,
    #[cfg(any(test, feature = "test-support"))]
    pub primary_sent: tokio::sync::Notify,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) primary_sent: tokio::sync::Notify,
    #[cfg(any(test, feature = "test-support"))]
    pub release_alias: tokio::sync::Notify,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) release_alias: tokio::sync::Notify,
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
pub(crate) fn drain_matching_hooks(
    rx: &mut broadcast::Receiver<HookEvent>,
    mut matched: impl FnMut(&HookEvent) -> bool,
    mut lagged: impl FnMut(u64),
) -> bool {
    use broadcast::error::TryRecvError;
    loop {
        match rx.try_recv() {
            Ok(event) if matched(&event) => return true,
            Ok(_) => {}
            Err(TryRecvError::Lagged(skipped)) => lagged(skipped),
            Err(TryRecvError::Empty | TryRecvError::Closed) => return false,
        }
    }
}

/// Publishes `event` to the live hook subscribers as the receiver would.
#[cfg(any(test, feature = "test-support"))]
pub fn publish_hook_event_for_tests(event: HookEvent) {
    let _ = HOOK_SERVER_STATE.event_tx.send(event);
}

pub fn hook_receiver_router() -> Router {
    observation_ingress::note_receiver_start();
    hook_receiver_router_with_state(HOOK_SERVER_STATE.clone())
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

    let command_session_id = query.session_id.as_deref().and_then(non_empty_string);
    let observed_payload_session_id = payload_session_id(&payload);
    // Persist-before-ACK: nothing below may run for a hook whose binding evidence is not durable.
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
    let hook_kind = HookEventKind::from_path(&event);
    let activity_accepted = matches!(
        ingress,
        observation_ingress::IngressOutcome::Proceed(_)
            | observation_ingress::IngressOutcome::Durable(_)
    );
    if activity_accepted
        && provider == "claude"
        && hook_kind == HookEventKind::StopFailure
        && let Some(refused) = observation_ingress::refusal(
            &state.relay_receipts,
            receipt_ticket.clone(),
            observation_ingress::record_failed_stop(&headers, &payload, ingress).await,
            &provider,
            &event,
        )
    {
        return refused;
    }
    // The sender stopped waiting: a late reply or wake-up would reach the next turn instead.
    if relay_receipts::reply_window_closed(&headers, Utc::now()) {
        tracing::info!(provider, event, ?ingress, "late hook observed detached");
        let body = json!({ "ok": true, "provider": provider, "event": event, "detached": true,
            "binding_observation": format!("{ingress:?}") });
        return finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true);
    }
    // Keep the launch-time query UUID as the hook wait/routing identity while
    // it is registered; replacing it would strand callers already waiting on
    // that stable key. After restart or a partial artifact cutover, fall back
    // to the registered payload UUID so stale settings cannot strand events.
    let command_is_registered = command_session_id.as_deref().is_some_and(|session_id| {
        crate::services::tui_prompt_dedupe::provider_session_is_registered(&provider, session_id)
    });
    let payload_is_registered = observed_payload_session_id
        .as_deref()
        .is_some_and(|session_id| {
            crate::services::tui_prompt_dedupe::provider_session_is_registered(
                &provider, session_id,
            )
        });
    let (session_id, alias_session_id) = hook_routing_session_ids(
        command_session_id,
        observed_payload_session_id,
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
        match crate::services::claude_tui::hook_output_guard::inspect_claude_hook_output(
            &payload,
            state.claude_projects_root.as_deref(),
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
                        hook_event::original_context(&headers).as_ref(),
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
        original_context: hook_event::original_context(&headers),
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
    let relay_published = headers
        .get(relay_receipts::RELAY_PUBLISHED_AT_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .map(|v| v.to_utc());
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
    if should_signal_prompt_ready(&event.provider, &event.kind) {
        // Wake any task currently awaiting prompt readiness. `notify_waiters`
        // is edge-triggered: signals fired with no current waiters are
        // intentionally dropped so `wait_for_prompt_ready` cannot latch onto
        // a stale Stop from a previous turn. The polling fallback in
        // `input::wait_for_prompt_ready` handles the missed-signal race.
        //
        // Note: this wake intentionally fires BEFORE the empty-payload drop
        // below so a Stop hook with an empty body (the common case) still
        // unblocks waiters. The body is irrelevant to the prompt-ready
        // signal — only the (provider, kind) tuple matters.
        PROMPT_READY_NOTIFY.notify_waiters();
    }
    // Issue #2665: empty-payload filter. Per the 2026-05-19 workflow audit,
    // one session alone accumulated 1,531 `hook_success` attachments whose
    // bodies averaged 12 bytes each (vs. ~80–100 byte envelopes). For
    // payloads that carry no event-specific content (only identifier echoes
    // already encoded in the request line), we still wake prompt-ready
    // waiters and we still log unknown event names — but we skip the
    // broadcast publish so downstream subscribers (rollout tail completion
    // detection, future telemetry pipelines) do not see the noise.
    //
    // Drop logic:
    // * `Stop` / `SubagentStop` events ARE useful even with empty bodies
    //   (they carry their semantics in the path), so they bypass the
    //   filter — `codex_completion_hook_matches` reads only kind+session,
    //   and dropping them would regress turn-completion detection.
    // * Every other event kind with `is_informational_empty_payload(payload) == true`
    //   is dropped at the broadcast boundary. The HTTP response stays 202
    //   so the relay CLI cannot tell — that contract is one-way fire-and-forget.
    let should_drop_broadcast = payload_is_noise
        && !matches!(
            event.kind,
            HookEventKind::Stop | HookEventKind::StopFailure | HookEventKind::SubagentStop
        );
    if !should_drop_broadcast {
        if let Some(key) = crate::services::claude_tui::hook_registry::RegistryKey::new(
            &event.provider,
            Some(event.session_id.as_str()),
            None,
        ) {
            crate::services::claude_tui::hook_registry::global().deliver(key, event.clone());
        }
        if let Some(alias_event) = alias_event.as_ref()
            && let Some(key) = crate::services::claude_tui::hook_registry::RegistryKey::new(
                &alias_event.provider,
                Some(alias_event.session_id.as_str()),
                None,
            )
        {
            crate::services::claude_tui::hook_registry::global().deliver(key, alias_event.clone());
        }
    }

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

    let body = json!({
        "ok": true,
        "provider": provider,
        "event": event_name,
        "session_id": session_id,
        "binding_observation": format!("{ingress:?}")
    });

    finish_hook_receipt(&state, receipt_ticket, StatusCode::ACCEPTED, body, true)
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

/// Returns `true` when the JSON payload carries no event-specific information
/// beyond the identifier fields already encoded in the receive URL.
///
/// The provider TUI hooks (Claude UserPromptSubmit, Codex completion echo,
/// etc.) frequently fire with a body that only re-states `session_id` /
/// `sessionId` / `provider` / `event` / empty arrays. The receive_hook path
/// already extracts session_id from the query string, so these copies add
/// pure noise to the broadcast bus and (downstream) to any persisted
/// telemetry.
///
/// Definition of "noise":
/// * Empty JSON object `{}` or `null`.
/// * Array (any size — the issue specifically calls out empty `attachments`
///   arrays as bloat).
/// * Object whose every value is one of:
///     - Null
///     - Empty string after trim
///     - Empty array
///     - Empty object
///     - A copy of `session_id`, `sessionId`, `provider`, `event`,
///       `event_name`, `kind`, `type` (identifier echoes — already routed)
///
/// Anything that contains a non-empty primitive field, a non-empty nested
/// object, or a non-empty array of non-identifier items is kept.
pub(crate) fn is_informational_empty_payload(payload: &Value) -> bool {
    match payload {
        Value::Null => true,
        Value::Object(map) if map.is_empty() => true,
        Value::Array(_) => {
            // Top-level arrays are uncommon for TUI hooks; treat as noise
            // because the relay CLI already converts empty stdin to `{}`,
            // so a top-level array can only come from the rare provider
            // that intentionally sends a list. Even then, an empty list
            // adds no broadcast value. A non-empty list with structured
            // entries is rare; if it appears in production we'll revisit.
            payload.as_array().is_some_and(Vec::is_empty)
        }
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
    value
        .trim()
        .chars()
        .enumerate()
        .flat_map(|(idx, ch)| {
            if ch == '-' || ch == ' ' {
                return vec!['_'];
            }
            if ch.is_ascii_uppercase() {
                let lower = ch.to_ascii_lowercase();
                if idx == 0 {
                    vec![lower]
                } else {
                    vec!['_', lower]
                }
            } else {
                vec![ch]
            }
        })
        .collect::<String>()
}

#[cfg(any(test, feature = "test-support"))]
pub static ENDPOINT_TEST_LOCK: LazyLock<std::sync::Mutex<()>> =
    LazyLock::new(|| std::sync::Mutex::new(()));

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    /// How long a wait for something that must happen polls before failing: a hang detector, not a
    /// bound of the contract, so a slow runner only makes a broken build fail later.
    const LIVENESS: std::time::Duration = std::time::Duration::from_secs(10);

    /// Issue #2665: a non-Stop hook with an informationally-empty body must
    /// NOT be published on the broadcast bus. The HTTP response stays 202 so
    /// the relay CLI cannot observe the drop (fire-and-forget contract). We
    /// use a short receive timeout because the broadcast channel has no
    /// natural sentinel — silence is the success signal.
    #[tokio::test]
    async fn receiver_drops_empty_payload_for_non_stop_event() {
        for (uri, payload, expected, stop_session) in [
            (
                "/hooks/claude/UserPromptSubmit?session_id=sess-empty",
                r#"{"session_id":"sess-empty"}"#,
                StatusCode::ACCEPTED,
                None,
            ),
            (
                "/hooks/claude/Stop?session_id=sess-stop",
                "{}",
                StatusCode::ACCEPTED,
                Some("sess-stop"),
            ),
            ("/hooks/claude/Stop", "{}", StatusCode::BAD_REQUEST, None),
        ] {
            let state = HookServerState::new();
            let mut rx = state.subscribe();
            let response = hook_receiver_router_with_state(state)
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from(payload))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{uri}");
            if let Some(session) = stop_session {
                let event = rx.recv().await.unwrap();
                assert_eq!(event.kind, HookEventKind::Stop);
                assert_eq!(event.session_id, session);
            } else if expected == StatusCode::ACCEPTED {
                let result =
                    tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await;
                assert!(
                    matches!(
                        result,
                        Err(_) | Ok(Err(broadcast::error::RecvError::Closed))
                    ),
                    "empty UserPromptSubmit escaped the broadcast filter: {result:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn stop_event_wakes_prompt_ready_waiter() {
        let notify = prompt_ready_notify();
        let waiter = tokio::spawn(async move {
            tokio::time::timeout(LIVENESS, notify.notified())
                .await
                .map_err(|_| "timeout")
        });

        // Give the waiter a moment to register before signaling.
        tokio::task::yield_now().await;
        // Drive via the same code path the HTTP receiver uses.
        let state = HookServerState::new();
        let app = hook_receiver_router_with_state(state);
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/hooks/claude/Stop?session_id=sess-wake")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"hook_event_name":"Stop"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);

        waiter
            .await
            .expect("waiter task did not panic")
            .expect("Stop event should wake prompt_ready_notify waiter");
    }

    // Note: a "negative wake" test against the global PROMPT_READY_NOTIFY is
    // intentionally omitted — concurrent tests in the same process can race on
    // the shared notify and flake the assertion. The pure-function predicate
    // `should_signal_prompt_ready_only_for_stop_kinds` below pins the
    // dispatch rule deterministically without touching global state.

    // -------- #2665 empty-payload filter --------

    #[test]
    fn published_endpoint_remains_stable_until_replaced_guard_drops() {
        let _guard = ENDPOINT_TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *HOOK_ENDPOINT
            .write()
            .unwrap_or_else(|error| error.into_inner()) = None;

        let first = publish_hook_endpoint("http://127.0.0.1:8791".to_string());
        assert_eq!(
            current_hook_endpoint().as_deref(),
            Some("http://127.0.0.1:8791")
        );

        let second = publish_hook_endpoint("http://127.0.0.1:8799".to_string());
        drop(first);
        assert_eq!(
            current_hook_endpoint().as_deref(),
            Some("http://127.0.0.1:8799")
        );

        drop(second);
        assert_eq!(current_hook_endpoint(), None);
    }
}
